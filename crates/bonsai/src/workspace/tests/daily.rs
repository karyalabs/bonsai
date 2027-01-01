//! The daily loop's commands, run the way a person does: by key, and from
//! the palette's actions.

use std::path::{Path, PathBuf};

use bonsai_git::{Head, InProgress};
use gpui_kit::{Entity, TestAppContext, VisualTestContext};

use super::{Section, Workspace, repository, setup};
use crate::{changes::Group, commands, refs::RefDialog, session::Session};

const STAGE_ALL: &str = if cfg!(target_os = "macos") {
    "cmd-shift-a"
} else {
    "ctrl-shift-a"
};

fn git(root: &Path, args: &[&str]) -> String {
    let git = bonsai_git::Git::locate(None).unwrap();
    let output = git
        .run(&git.command(args.iter().copied()).cwd(root))
        .unwrap();
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A repository on `main` with two commits, and `topic` with one of its
/// own, both changing `a.txt` when `clash`.
fn branches(dir: &Path, clash: bool) -> PathBuf {
    let root = repository(dir, "alpha");
    for (key, value) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        git(&root, &["config", key, value]);
    }
    let commit = |name: &str, text: &str, message: &str| {
        std::fs::write(root.join(name), text).unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", message]);
    };
    commit("a.txt", "base\n", "base");
    git(&root, &["switch", "-qc", "topic"]);
    commit(if clash { "a.txt" } else { "t.txt" }, "topic\n", "on topic");
    git(&root, &["switch", "-q", "main"]);
    commit("a.txt", "main\n", "on main");
    root
}

fn open<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_path(root, true, cx).unwrap();
    });
    settle(cx);
    (workspace, cx)
}

/// Lets what was asked finish, and the window draw and its dialogs fade.
fn settle(cx: &mut VisualTestContext) {
    for _ in 0..4 {
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.refresh();
        });
    }
    cx.run_until_parked();
}

/// Presses ⌘F. Off the Mac its key is also Toggle Full Screen's, whose
/// Ctrl and "secondary" are the same there, so the command is sent.
fn find(cx: &mut VisualTestContext) {
    if cfg!(target_os = "macos") {
        cx.simulate_keystrokes("cmd-f");
    } else {
        cx.dispatch_action(commands::Find);
    }
    settle(cx);
}

fn said(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> bool {
    workspace.read_with(cx, |w, cx| {
        w.toasts.read(cx).contains("workspace.nothing-to-do")
    })
}

#[gpui_kit::test]
fn find_goes_to_the_search_of_the_screen_shown(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    std::fs::write(root.join("new.txt"), "x").unwrap();
    std::fs::write(root.join("other.txt"), "x").unwrap();
    let (workspace, cx) = open(cx, &root);
    let changes = workspace.read_with(cx, |w, _| w.tabs[w.active].changes.clone());

    find(cx);
    cx.simulate_input("new");
    settle(cx);
    let listed = |cx: &mut VisualTestContext| {
        changes.read_with(cx, |changes, _| {
            changes.rows().iter().filter(|r| r.change.is_some()).count()
        })
    };
    assert_eq!(listed(cx), 1);
    // Again from inside the box, what's there is replaced.
    find(cx);
    cx.simulate_input("txt");
    settle(cx);
    assert_eq!(listed(cx), 2);

    cx.dispatch_action(commands::ShowHistory);
    settle(cx);
    find(cx);
    cx.simulate_input("on topic");
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    settle(cx);
    let history = workspace.read_with(cx, |w, _| w.history_view().unwrap());
    history.read_with(cx, |history, _| {
        assert_eq!(history.commits().len(), 1);
        assert_eq!(history.commits()[0].summary, "on topic");
    });

    cx.dispatch_action(commands::ShowFiles);
    settle(cx);
    find(cx);
    cx.simulate_input("zzz");
    settle(cx);
    let files = workspace.read_with(cx, |w, _| w.files_view().unwrap());
    files.read_with(cx, |files, _| assert_eq!(files.filter_text(), "zzz"));

    // A screen without one says so, and the palette keeps its own box.
    assert!(!said(&workspace, cx));
    cx.dispatch_action(commands::ShowInsights);
    settle(cx);
    find(cx);
    assert!(said(&workspace, cx));
}

#[gpui_kit::test]
fn stages_unstages_discards_and_amends_from_anywhere(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    std::fs::write(root.join("a.txt"), "edited\n").unwrap();
    std::fs::write(root.join("new.txt"), "x").unwrap();
    let (workspace, cx) = open(cx, &root);
    cx.dispatch_action(commands::ShowHistory);
    settle(cx);

    cx.simulate_keystrokes(STAGE_ALL);
    settle(cx);
    assert_eq!(
        git(&root, &["status", "--porcelain"]),
        "M  a.txt\nA  new.txt"
    );
    workspace.read_with(cx, |w, _| assert_eq!(w.section(), Section::Changes));

    cx.dispatch_action(commands::UnstageAll);
    settle(cx);
    assert_eq!(git(&root, &["diff", "--cached", "--name-only"]), "");

    // Discarding asks first.
    cx.dispatch_action(commands::DiscardAll);
    settle(cx);
    assert!(root.join("new.txt").exists());
    workspace.read_with(cx, |w, cx| {
        let changes = w.tabs[w.active].changes.read(cx);
        assert!(changes.is_asking_to_discard());
        assert!(changes.rows().iter().all(|r| r.group != Group::Staged));
    });
    cx.simulate_keystrokes("escape");
    settle(cx);

    cx.dispatch_action(commands::AmendLastCommit);
    settle(cx);
    workspace.read_with(cx, |w, cx| {
        let composer = w.tabs[w.active].changes.read(cx).composer().unwrap();
        assert!(composer.read(cx).is_amending());
        assert_eq!(composer.read(cx).message(cx), "on main");
    });

    assert!(!said(&workspace, cx));
    cx.dispatch_action(commands::ApplyLatestStash);
    settle(cx);
    assert!(said(&workspace, cx));
    git(&root, &["stash", "-u"]);
    cx.dispatch_action(commands::Refresh);
    settle(cx);
    cx.dispatch_action(commands::ApplyLatestStash);
    settle(cx);
    assert!(root.join("new.txt").exists());
    assert_eq!(git(&root, &["stash", "list"]), "");
}

#[gpui_kit::test]
fn picks_a_branch_to_merge_or_rebase_onto(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    let (workspace, cx) = open(cx, &root);
    let before = git(&root, &["rev-parse", "HEAD"]);
    let refs = workspace.read_with(cx, |w, _| w.active_refs().unwrap());

    cx.dispatch_action(commands::MergeBranch);
    settle(cx);
    // The current branch isn't offered, so topic is first.
    cx.simulate_keystrokes("enter");
    settle(cx);
    refs.read_with(cx, |refs, _| {
        assert_eq!(
            refs.dialog(),
            Some(&RefDialog::Integrate {
                revision: "topic".into()
            })
        );
    });
    // It only asks: nothing is merged yet.
    assert_eq!(git(&root, &["rev-parse", "HEAD"]), before);
    cx.simulate_keystrokes("escape");
    settle(cx);
    refs.read_with(cx, |refs, _| assert_eq!(refs.dialog(), None));

    cx.dispatch_action(commands::RebaseBranch);
    settle(cx);
    cx.simulate_input("top");
    settle(cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    refs.read_with(cx, |refs, _| {
        assert!(
            matches!(refs.dialog(), Some(RefDialog::Integrate { revision }) if revision == "topic")
        );
        assert!(refs.is_set_to_rebase());
    });
    assert_eq!(git(&root, &["rev-parse", "HEAD"]), before);
}

#[gpui_kit::test]
fn finishes_or_aborts_what_is_in_progress(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), true);
    let (workspace, cx) = open(cx, &root);
    let palette = |cx: &mut VisualTestContext| {
        cx.dispatch_action(commands::ShowCommandPalette);
        settle(cx);
        let found = workspace.read_with(cx, |w, _| {
            let offered = ["repository.continue", "repository.skip", "repository.abort"]
                .into_iter()
                .filter(|id| !w.palette_hidden.contains(id))
                .collect::<Vec<_>>();
            (offered, w.palette_suggestions[0].label.clone())
        });
        cx.simulate_keystrokes("escape");
        settle(cx);
        found
    };
    assert_eq!(palette(cx).0, Vec::<&str>::new());
    cx.dispatch_action(commands::AbortOperation);
    settle(cx);
    assert!(said(&workspace, cx));

    let merge = |cx: &mut VisualTestContext| {
        let git = bonsai_git::Git::locate(None).unwrap();
        assert!(
            git.run(&git.command(["merge", "topic"]).cwd(&root))
                .is_err()
        );
        cx.dispatch_action(commands::Refresh);
        settle(cx);
    };
    merge(cx);
    // A conflict holds Continue back, by command too.
    assert_eq!(palette(cx).0, ["repository.abort"]);
    cx.dispatch_action(commands::ContinueOperation);
    settle(cx);
    assert!(root.join(".git/MERGE_HEAD").exists());
    // And Stage All doesn't take the markers for a resolution.
    cx.dispatch_action(commands::StageAll);
    settle(cx);
    assert!(git(&root, &["status", "--porcelain"]).contains("UU a.txt"));
    cx.dispatch_action(commands::AbortOperation);
    settle(cx);
    assert!(!root.join(".git/MERGE_HEAD").exists());

    merge(cx);
    std::fs::write(root.join("a.txt"), "both\n").unwrap();
    git(&root, &["add", "a.txt"]);
    cx.dispatch_action(commands::Refresh);
    settle(cx);
    let (offered, first) = palette(cx);
    assert_eq!(offered, ["repository.continue", "repository.abort"]);
    assert_eq!(first, "Finish the merge");
    cx.dispatch_action(commands::ContinueOperation);
    settle(cx);
    assert_eq!(git(&root, &["rev-list", "--count", "HEAD^2"]), "2");
    workspace.read_with(cx, |w, cx| {
        let snapshot = w.active_model().unwrap().read(cx).snapshot().unwrap();
        assert_eq!(snapshot.operation, None::<InProgress>);
        assert!(matches!(&snapshot.head, Head::Branch { name, .. } if name == "main"));
    });
}

/// Aborting takes half-resolved conflicts away, and ⌘Z brings them back.
#[gpui_kit::test]
fn undoes_an_abort(cx: &mut TestAppContext) {
    for rebase in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = branches(dir.path(), true);
        let (workspace, cx) = open(cx, &root);
        let program = bonsai_git::Git::locate(None).unwrap();
        let start = [if rebase { "rebase" } else { "merge" }, "topic"];
        assert!(program.run(&program.command(start).cwd(&root)).is_err());
        std::fs::write(root.join("a.txt"), "half by hand\n").unwrap();
        cx.dispatch_action(commands::Refresh);
        settle(cx);
        let status = git(&root, &["status", "--porcelain=v2", "--branch"]);

        cx.dispatch_action(commands::AbortOperation);
        settle(cx);
        let model = workspace.read_with(cx, |w, _| w.active_model().unwrap().clone());
        model.read_with(cx, |model, _| {
            assert_eq!(model.snapshot().unwrap().operation, None);
            assert_eq!(model.undo_name(), Some("Abort"));
        });
        assert_eq!(git(&root, &["status", "--porcelain"]), "");

        cx.simulate_keystrokes("secondary-z");
        settle(cx);
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "half by hand\n"
        );
        assert_eq!(
            git(&root, &["status", "--porcelain=v2", "--branch"]),
            status
        );
        model.read_with(cx, |model, _| {
            let snapshot = model.snapshot().unwrap();
            assert_eq!(
                snapshot.operation,
                Some(if rebase {
                    InProgress::Rebase
                } else {
                    InProgress::Merge
                })
            );
            assert_eq!(model.undo_name(), None);
            assert_eq!(model.redo_name(), None);
        });
    }
}

/// ⌘Z right after Abort means the abort, also when it's still at work, and
/// not the commit before it.
#[gpui_kit::test]
fn undoes_an_abort_that_is_still_running(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), true);
    let (workspace, cx) = open(cx, &root);
    let model = workspace.read_with(cx, |w, _| w.active_model().unwrap().clone());
    model.update(cx, |model, cx| {
        let commit = ["commit", "-qm", "before", "--allow-empty"];
        model.run(
            "Commit",
            move |r| {
                r.git()
                    .run(&r.git().command(commit).cwd(r.root()))
                    .map(|_| ())
            },
            cx,
        );
    });
    settle(cx);
    let head = git(&root, &["rev-parse", "HEAD"]);
    let program = bonsai_git::Git::locate(None).unwrap();
    assert!(
        program
            .run(&program.command(["merge", "topic"]).cwd(&root))
            .is_err()
    );
    std::fs::write(root.join("a.txt"), "half by hand\n").unwrap();
    cx.dispatch_action(commands::Refresh);
    settle(cx);

    // All in one go, before the abort is done. What waits behind it runs
    // after the undo, and is refused in the middle of a merge.
    workspace.update(cx, |w, cx| {
        let changes = w.tabs[w.active].changes.clone();
        changes.update(cx, |changes, cx| {
            changes.resolve_operation(bonsai_git::OperationAction::Abort, cx);
        });
        model.update(cx, |model, cx| {
            let commit = ["commit", "-qm", "after", "--allow-empty"];
            model.run(
                "Commit",
                move |r| {
                    r.git()
                        .run(&r.git().command(commit).cwd(r.root()))
                        .map(|_| ())
                },
                cx,
            );
        });
        w.step_history(false, cx);
    });
    settle(cx);
    assert_eq!(git(&root, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "half by hand\n"
    );
    model.read_with(cx, |model, _| {
        let snapshot = model.snapshot().unwrap();
        assert_eq!(snapshot.operation, Some(InProgress::Merge));
        assert_eq!(model.undo_name(), Some("Commit"));
    });
}

/// An abort that would lose what Bonsai can't save doesn't start.
#[gpui_kit::test]
fn stops_an_abort_that_would_lose_a_repository(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), true);
    let (workspace, cx) = open(cx, &root);
    let program = bonsai_git::Git::locate(None).unwrap();
    assert!(
        program
            .run(&program.command(["rebase", "topic"]).cwd(&root))
            .is_err()
    );
    std::fs::remove_file(root.join("a.txt")).unwrap();
    git(&root, &["init", "-q", "a.txt"]);
    cx.dispatch_action(commands::Refresh);
    settle(cx);

    cx.dispatch_action(commands::AbortOperation);
    settle(cx);
    assert!(root.join("a.txt/.git/HEAD").exists());
    let model = workspace.read_with(cx, |w, _| w.active_model().unwrap().clone());
    model.read_with(cx, |model, _| {
        let snapshot = model.snapshot().unwrap();
        assert_eq!(snapshot.operation, Some(InProgress::Rebase));
        assert_eq!(model.undo_name(), None);
    });
}

#[gpui_kit::test]
fn opens_the_tag_and_remote_dialogs(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    let (workspace, cx) = open(cx, &root);
    let refs = workspace.read_with(cx, |w, _| w.active_refs().unwrap());
    cx.dispatch_action(commands::NewTag);
    settle(cx);
    cx.simulate_input("v1");
    settle(cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert_eq!(git(&root, &["tag", "--points-at", "HEAD"]), "v1");
    cx.dispatch_action(commands::AddRemote);
    settle(cx);
    refs.read_with(cx, |refs, _| {
        assert_eq!(refs.dialog(), Some(&RefDialog::AddRemote));
    });
}

/// Escape used to leave the keyboard with the closed box, so no shortcut
/// worked until the next click.
#[gpui_kit::test]
fn shortcuts_work_after_escape_closes_a_picker(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    let (workspace, cx) = open(cx, &root);
    let pickers: [fn(&mut VisualTestContext); 3] = [
        |cx| cx.dispatch_action(commands::ShowCommandPalette),
        |cx| cx.dispatch_action(commands::SwitchBranch),
        |cx| cx.dispatch_action(commands::GoToFile),
    ];
    for (i, picker) in pickers.into_iter().enumerate() {
        cx.dispatch_action(commands::ShowChanges);
        settle(cx);
        find(cx);
        let before = cx.update(|window, cx| window.focused(cx));
        picker(cx);
        settle(cx);
        // ⌘F in the picker isn't for the view behind it.
        let inside = cx.update(|window, cx| window.focused(cx));
        assert_ne!(before, inside);
        find(cx);
        assert_eq!(inside, cx.update(|window, cx| window.focused(cx)));
        cx.simulate_keystrokes("escape");
        settle(cx);
        // Back to the field it was opened from.
        assert_eq!(before, cx.update(|window, cx| window.focused(cx)), "{i}");
        cx.dispatch_action(commands::ShowHistory);
        settle(cx);
        workspace.read_with(cx, |w, _| assert_eq!(w.section(), Section::History));
        // The field left with Changes: the keyboard isn't lost with it.
        cx.update(|window, _| {
            assert!(
                window
                    .context_stack()
                    .iter()
                    .any(|c| c.contains("Workspace"))
            );
        });
    }
}

fn toggle_sidebar_closed(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    if workspace.read_with(cx, |w, _| w.session.sidebar_open) {
        cx.dispatch_action(commands::ToggleSidebar);
        settle(cx);
    }
}

/// The dialogs are the sidebar's, which used to draw them: with it closed
/// these commands did nothing.
#[gpui_kit::test]
fn branch_and_tag_dialogs_open_with_the_sidebar_closed(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    let (workspace, cx) = open(cx, &root);
    toggle_sidebar_closed(&workspace, cx);
    cx.dispatch_action(commands::NewTag);
    settle(cx);
    cx.simulate_input("v1");
    settle(cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert_eq!(git(&root, &["tag", "--points-at", "HEAD"]), "v1");

    cx.dispatch_action(commands::MergeBranch);
    settle(cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    let refs = workspace.read_with(cx, |w, _| w.active_refs().unwrap());
    refs.read_with(cx, |refs, _| assert!(refs.dialog().is_some()));
    // Open for real: Escape closes it.
    cx.simulate_keystrokes("escape");
    settle(cx);
    refs.read_with(cx, |refs, _| assert_eq!(refs.dialog(), None));

    // Opening the sidebar meanwhile leaves the dialog, and its field, be.
    cx.dispatch_action(commands::NewTag);
    settle(cx);
    cx.simulate_input("v");
    cx.dispatch_action(commands::ToggleSidebar);
    settle(cx);
    cx.simulate_input("2");
    settle(cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert_eq!(git(&root, &["tag", "--points-at", "HEAD"]), "v1\nv2");
}

/// The box used to fill with the message last read, another branch's.
#[gpui_kit::test]
fn amend_fills_in_the_message_of_the_commit_checked_out(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    std::fs::write(root.join("new.txt"), "x").unwrap();
    let (workspace, cx) = open(cx, &root);
    let composer = workspace.read_with(cx, |w, cx| {
        let changes = w.tabs[w.active].changes.read(cx);
        changes.composer().cloned().unwrap()
    });
    let message = |cx: &mut VisualTestContext| {
        composer.read_with(cx, crate::composer::CommitComposer::message)
    };

    // Switched in a terminal, and not read yet.
    git(&root, &["switch", "-q", "topic"]);
    cx.dispatch_action(commands::AmendLastCommit);
    settle(cx);
    assert_eq!(message(cx), "on topic");
    // The keyboard is in the summary.
    cx.simulate_keystrokes("end");
    cx.simulate_input("!");
    settle(cx);
    assert_eq!(message(cx), "on topic!");

    // An edited message stays; one as filled in follows the commit.
    git(&root, &["switch", "-q", "main"]);
    cx.dispatch_action(commands::Refresh);
    settle(cx);
    assert_eq!(message(cx), "on topic!");
    composer.update_in(cx, |c, window, cx| {
        c.set_message("", window, cx);
        c.set_amend(true, window, cx);
    });
    settle(cx);
    assert_eq!(message(cx), "on main");
    git(&root, &["switch", "-q", "topic"]);
    cx.dispatch_action(commands::Refresh);
    settle(cx);
    assert_eq!(message(cx), "on topic");
    composer.update_in(cx, |c, window, cx| c.set_amend(false, window, cx));
    settle(cx);
    assert_eq!(message(cx), "");
}

#[gpui_kit::test]
fn amends_from_a_screen_opened_before_changes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_path(&root, true, cx).unwrap();
        workspace.set_section(Section::History, cx);
    });
    settle(cx);
    cx.dispatch_action(commands::AmendLastCommit);
    settle(cx);
    workspace.read_with(cx, |w, cx| {
        let composer = w.tabs[w.active].changes.read(cx).composer().unwrap();
        assert_eq!(composer.read(cx).message(cx), "on main");
    });
}

/// A second Skip before the first is done would drop a commit unseen.
#[gpui_kit::test]
fn skips_one_commit_at_a_time(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), true);
    for text in ["main 2\n", "main 3\n"] {
        std::fs::write(root.join("a.txt"), text).unwrap();
        git(&root, &["commit", "-qam", text.trim()]);
    }
    let program = bonsai_git::Git::locate(None).unwrap();
    assert!(
        program
            .run(&program.command(["rebase", "topic"]).cwd(&root))
            .is_err()
    );
    let (workspace, cx) = open(cx, &root);
    cx.update(|window, cx| {
        window.dispatch_action(Box::new(commands::SkipOperation), cx);
        window.dispatch_action(Box::new(commands::SkipOperation), cx);
    });
    settle(cx);
    assert!(said(&workspace, cx));
    let done = std::fs::read_to_string(root.join(".git/rebase-merge/msgnum")).unwrap();
    assert_eq!(done.trim(), "2");
}

#[gpui_kit::test]
fn stage_all_waits_for_the_dialog_over_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    std::fs::write(root.join("new.txt"), "x").unwrap();
    let (_, cx) = open(cx, &root);
    cx.dispatch_action(commands::NewTag);
    settle(cx);
    cx.simulate_keystrokes(STAGE_ALL);
    settle(cx);
    assert_eq!(git(&root, &["diff", "--cached", "--name-only"]), "");
    cx.simulate_keystrokes("escape");
    settle(cx);
    cx.simulate_keystrokes(STAGE_ALL);
    settle(cx);
    assert_eq!(git(&root, &["diff", "--cached", "--name-only"]), "new.txt");
}

#[gpui_kit::test]
fn a_filter_left_in_changes_does_not_narrow_stage_all(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    std::fs::write(root.join("new.txt"), "x").unwrap();
    std::fs::write(root.join("other.txt"), "x").unwrap();
    let (workspace, cx) = open(cx, &root);
    find(cx);
    cx.simulate_input("new");
    settle(cx);
    // On Changes the filter is there to see, and holds.
    cx.dispatch_action(commands::StageAll);
    settle(cx);
    assert_eq!(git(&root, &["diff", "--cached", "--name-only"]), "new.txt");
    cx.dispatch_action(commands::ShowHistory);
    settle(cx);
    cx.dispatch_action(commands::StageAll);
    settle(cx);
    assert_eq!(
        git(&root, &["diff", "--cached", "--name-only"]),
        "new.txt\nother.txt"
    );
    workspace.read_with(cx, |w, cx| {
        assert!(!w.tabs[w.active].changes.read(cx).is_filtered());
    });
}

#[gpui_kit::test]
fn the_palette_puts_the_command_typed_in_full_first(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    let (workspace, cx) = open(cx, &root);
    cx.dispatch_action(commands::ShowCommandPalette);
    settle(cx);
    cx.simulate_input("find");
    settle(cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    // Find ran, not Find Secrets: a clean Changes has nothing to search.
    assert!(said(&workspace, cx));
}

#[gpui_kit::test]
fn a_bisect_is_left_to_its_own_bar(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    git(&root, &["bisect", "start"]);
    let (workspace, cx) = open(cx, &root);
    workspace.read_with(cx, |w, cx| {
        let snapshot = w.active_model().unwrap().read(cx).snapshot().unwrap();
        assert_eq!(snapshot.operation, Some(InProgress::Bisect));
        let changes = w.tabs[w.active].changes.read(cx);
        assert_eq!(
            super::super::daily::hidden_operations(changes, cx).count(),
            3
        );
    });
}

/// A splitter takes the keyboard when dragged, and has a dialog's key
/// context.
#[gpui_kit::test]
fn stage_all_works_after_dragging_a_splitter(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    std::fs::write(root.join("new.txt"), "x").unwrap();
    let (workspace, cx) = open(cx, &root);
    let width = workspace.read_with(cx, |w, _| w.session.sidebar_width);
    let at = gpui_kit::point(gpui_kit::px(width), gpui_kit::px(400.));
    cx.simulate_click(at, gpui_kit::Modifiers::default());
    settle(cx);
    cx.update(|window, _| {
        let context = window.context_stack();
        assert!(context.iter().any(|c| c.contains("GpuicnDismiss")));
    });
    cx.simulate_keystrokes(STAGE_ALL);
    settle(cx);
    assert_eq!(git(&root, &["diff", "--cached", "--name-only"]), "new.txt");
}

/// The undone message used to be lost to the commit before it.
#[gpui_kit::test]
fn undoing_a_commit_ends_amending_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    std::fs::write(root.join("a.txt"), "edited\n").unwrap();
    let (workspace, cx) = open(cx, &root);
    let composer = workspace.read_with(cx, |w, cx| {
        let changes = w.tabs[w.active].changes.read(cx);
        changes.composer().cloned().unwrap()
    });
    composer.update_in(cx, |c, window, cx| {
        c.set_message("edit it", window, cx);
        c.commit(cx);
    });
    settle(cx);
    assert_eq!(git(&root, &["log", "-1", "--format=%s"]), "edit it");
    cx.dispatch_action(commands::AmendLastCommit);
    settle(cx);
    composer.read_with(cx, |c, cx| assert_eq!(c.message(cx), "edit it"));
    cx.dispatch_action(commands::Undo);
    settle(cx);
    settle(cx);
    assert_eq!(git(&root, &["log", "-1", "--format=%s"]), "on main");
    workspace.read_with(cx, |w, cx| {
        let composer = w.tabs[w.active].changes.read(cx).composer().unwrap();
        assert!(!composer.read(cx).is_amending());
        assert_eq!(composer.read(cx).message(cx), "edit it");
    });
}

fn conflict_view(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<crate::conflict_view::ConflictView> {
    workspace.read_with(cx, |w, _| w.tabs[w.active].conflict.clone())
}

fn composer(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<crate::composer::CommitComposer> {
    workspace.read_with(cx, |w, cx| {
        w.tabs[w.active]
            .changes
            .read(cx)
            .composer()
            .cloned()
            .unwrap()
    })
}

/// Starts `args`, which stops on a conflict.
fn stop_on_conflict(root: &Path, args: &[&str]) {
    let program = bonsai_git::Git::locate(None).unwrap();
    let _ = program.run(&program.command(args.iter().copied()).cwd(root));
}

fn by_hand(text: &str) -> bonsai_git::Resolution {
    bonsai_git::Resolution::Custom(vec![text.into()])
}

/// Two commits on main that each conflict with topic, stopped on the first.
fn rebase_with_two_stops(dir: &Path) -> PathBuf {
    let root = branches(dir, true);
    std::fs::write(root.join("a.txt"), "main 2\n").unwrap();
    git(&root, &["commit", "-qam", "main 2"]);
    stop_on_conflict(&root, &["rebase", "topic"]);
    root
}

#[gpui_kit::test]
fn the_next_commits_conflict_starts_without_the_last_ones_choice(cx: &mut TestAppContext) {
    for action in [0, 1] {
        let dir = tempfile::tempdir().unwrap();
        let root = rebase_with_two_stops(dir.path());
        let (workspace, cx) = open(cx, &root);
        let conflict = conflict_view(&workspace, cx);
        conflict.update(cx, |c, cx| {
            c.resolve(0, Some(by_hand("for the first\n")), cx);
        });
        if action == 0 {
            cx.dispatch_action(commands::SkipOperation);
        } else {
            conflict.update(cx, crate::conflict_view::ConflictView::save);
            settle(cx);
            cx.dispatch_action(commands::ContinueOperation);
        }
        settle(cx);
        // What's shown is what the file holds now, with nothing chosen.
        conflict.read_with(cx, |c, _| {
            assert!(c.is_shown());
            assert_eq!(c.resolutions(), [None]);
            let crate::conflict_view::Status::Ready(segments) = c.status() else {
                panic!("{:?}", c.status());
            };
            let on_disk = std::fs::read_to_string(root.join("a.txt")).unwrap();
            assert_eq!(*segments, bonsai_git::parse_conflicts(&on_disk));
        });
        conflict.update(cx, |c, cx| {
            c.resolve(0, Some(bonsai_git::Resolution::Theirs), cx);
            c.save(cx);
        });
        settle(cx);
        cx.dispatch_action(commands::ContinueOperation);
        settle(cx);
        assert_eq!(git(&root, &["show", "HEAD:a.txt"]).trim(), "main 2");
    }
}

#[gpui_kit::test]
fn saving_a_resolution_keeps_edits_made_elsewhere_and_can_be_undone(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), true);
    stop_on_conflict(&root, &["merge", "topic"]);
    let (workspace, cx) = open(cx, &root);
    let conflict = conflict_view(&workspace, cx);
    let before = std::fs::read_to_string(root.join("a.txt")).unwrap();
    conflict.update(cx, |c, cx| c.resolve(0, Some(by_hand("mine\n")), cx));
    // Saved in an editor, with the app not told yet.
    let edited = format!("{before}an hour of work\n");
    std::fs::write(root.join("a.txt"), &edited).unwrap();
    conflict.update(cx, crate::conflict_view::ConflictView::save);
    settle(cx);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        edited,
        "nothing was written over it"
    );
    // The view caught up and the choice is still there to save.
    conflict.read_with(cx, |c, _| {
        assert_eq!(c.resolutions(), [Some(by_hand("mine\n"))]);
    });
    conflict.update(cx, crate::conflict_view::ConflictView::save);
    settle(cx);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "mine\nan hour of work\n"
    );
    assert!(git(&root, &["status", "--porcelain"]).starts_with("M "));
    // Undo brings the conflict back, in the middle of the merge.
    cx.dispatch_action(commands::Undo);
    settle(cx);
    assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), edited);
    assert!(
        git(&root, &["status", "--porcelain"]).starts_with("UU"),
        "it's a conflict again"
    );
    cx.dispatch_action(commands::Redo);
    settle(cx);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "mine\nan hour of work\n"
    );
    assert!(git(&root, &["status", "--porcelain"]).starts_with("M "));
}

#[gpui_kit::test]
fn taking_a_side_over_a_hand_merge_can_be_undone(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), true);
    stop_on_conflict(&root, &["merge", "topic"]);
    std::fs::write(root.join("a.txt"), "merged by hand\n").unwrap();
    let (workspace, cx) = open(cx, &root);
    let conflict = conflict_view(&workspace, cx);
    conflict.update(cx, |c, cx| c.take_side(bonsai_git::Side::Ours, cx));
    settle(cx);
    assert_ne!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "merged by hand\n"
    );
    cx.dispatch_action(commands::Undo);
    settle(cx);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "merged by hand\n"
    );
}

#[gpui_kit::test]
fn choices_in_one_conflicted_file_wait_while_another_is_open(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), true);
    for (branch, text) in [("topic", "T\n"), ("main", "M\n")] {
        git(&root, &["switch", "-q", branch]);
        std::fs::write(root.join("b.txt"), text).unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "b"]);
    }
    stop_on_conflict(&root, &["merge", "topic"]);
    let (workspace, cx) = open(cx, &root);
    let conflict = conflict_view(&workspace, cx);
    let kind = bonsai_git::ConflictKind::BothModified;
    let show = |path: &str, cx: &mut VisualTestContext| {
        conflict.update(cx, |c, cx| c.show(path.into(), kind, cx));
        settle(cx);
    };
    show("a.txt", cx);
    conflict.update(cx, |c, cx| c.resolve(0, Some(by_hand("typed\n")), cx));
    show("b.txt", cx);
    conflict.read_with(cx, |c, _| assert_eq!(c.resolutions(), [None]));
    show("a.txt", cx);
    conflict.read_with(cx, |c, _| {
        assert_eq!(c.resolutions(), [Some(by_hand("typed\n"))]);
    });
}

#[gpui_kit::test]
fn unstage_all_waits_for_a_merge_to_end(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), true);
    git(&root, &["switch", "-q", "topic"]);
    std::fs::write(root.join("b.txt"), "topic's other file\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "b"]);
    git(&root, &["switch", "-q", "main"]);
    stop_on_conflict(&root, &["merge", "topic"]);
    let (workspace, cx) = open(cx, &root);
    let before = git(&root, &["status", "--porcelain"]);
    cx.dispatch_action(commands::UnstageAll);
    settle(cx);
    assert_eq!(git(&root, &["status", "--porcelain"]), before);
    assert!(said(&workspace, cx));
}

#[gpui_kit::test]
fn amend_pressed_while_a_commit_is_checked_leaves_it_a_new_commit(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    let before = git(&root, &["rev-list", "--count", "HEAD"]);
    std::fs::write(root.join("a.txt"), "edited\n").unwrap();
    let (workspace, cx) = open(cx, &root);
    composer(&workspace, cx).update_in(cx, |c, window, cx| {
        c.set_message("a new commit", window, cx);
    });
    settle(cx);
    cx.update(|window, cx| {
        window.dispatch_action(Box::new(commands::Commit), cx);
        window.dispatch_action(Box::new(commands::AmendLastCommit), cx);
    });
    settle(cx);
    let count = |text: &str| text.trim().parse::<usize>().unwrap();
    assert_eq!(
        count(&git(&root, &["rev-list", "--count", "HEAD"])),
        count(&before) + 1
    );
    assert_eq!(
        git(&root, &["log", "-1", "--format=%s"]).trim(),
        "a new commit"
    );
}

#[gpui_kit::test]
fn amend_never_moves_to_another_commit(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    let topic = git(&root, &["rev-parse", "topic"]);
    let (workspace, cx) = open(cx, &root);
    cx.dispatch_action(commands::AmendLastCommit);
    settle(cx);
    let composer = composer(&workspace, cx);
    composer.update_in(cx, |c, window, cx| {
        c.set_message("main, reworded", window, cx);
    });
    // A terminal switches branches, and the commit is asked for before the
    // app has noticed.
    git(&root, &["switch", "-q", "topic"]);
    cx.dispatch_action(commands::Commit);
    settle(cx);
    assert_eq!(git(&root, &["rev-parse", "topic"]), topic);
    // Once it has, Amend is off and the message is still there.
    cx.dispatch_action(commands::Refresh);
    settle(cx);
    composer.read_with(cx, |c, cx| {
        assert!(!c.is_amending());
        assert_eq!(c.message(cx), "main, reworded");
    });
}

#[gpui_kit::test]
fn undoing_a_commit_turns_amend_off_and_keeps_an_edited_message(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    std::fs::write(root.join("a.txt"), "edited\n").unwrap();
    let (workspace, cx) = open(cx, &root);
    let composer = composer(&workspace, cx);
    composer.update_in(cx, |c, window, cx| {
        c.set_message("edit it", window, cx);
        c.commit(cx);
    });
    settle(cx);
    cx.dispatch_action(commands::AmendLastCommit);
    settle(cx);
    composer.update_in(cx, |c, window, cx| {
        c.set_message("edit it better", window, cx);
    });
    cx.dispatch_action(commands::Undo);
    settle(cx);
    composer.read_with(cx, |c, cx| {
        assert!(!c.is_amending());
        assert_eq!(c.message(cx), "edit it better");
    });
}

#[gpui_kit::test]
fn merging_a_branch_takes_it_and_not_a_tag_of_its_name(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    git(&root, &["tag", "topic", "main"]);
    let (workspace, cx) = open(cx, &root);
    cx.dispatch_action(commands::MergeBranch);
    settle(cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    let refs = workspace.read_with(cx, |w, _| w.active_refs().unwrap());
    let revision = refs.read_with(cx, |refs, _| match refs.dialog() {
        Some(RefDialog::Integrate { revision }) => revision.clone(),
        other => panic!("{other:?}"),
    });
    assert_eq!(revision, "refs/heads/topic");
    refs.update(cx, |refs, cx| refs.merge(revision, cx));
    settle(cx);
    assert!(root.join("t.txt").exists());
    assert_eq!(
        git(&root, &["log", "-1", "--format=%s"]).trim(),
        "Merge branch 'topic'"
    );
}

#[gpui_kit::test]
fn edits_survive_redoing_a_hard_reset(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    std::fs::write(root.join("a.txt"), "precious\n").unwrap();
    let (workspace, cx) = open(cx, &root);
    let refs = workspace.read_with(cx, |w, _| w.active_refs().unwrap());
    refs.update(cx, |r, cx| {
        r.reset("HEAD~1".into(), bonsai_git::ResetMode::Hard, cx);
    });
    settle(cx);
    cx.dispatch_action(commands::Undo);
    settle(cx);
    cx.dispatch_action(commands::Redo);
    settle(cx);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "base
"
    );
    cx.dispatch_action(commands::Undo);
    settle(cx);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "precious\n"
    );
}

#[gpui_kit::test]
fn undo_leaves_a_finished_merges_files_alone(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), true);
    stop_on_conflict(&root, &["merge", "topic"]);
    let (workspace, cx) = open(cx, &root);
    let conflict = conflict_view(&workspace, cx);
    conflict.update(cx, |c, cx| {
        c.resolve(0, Some(by_hand("merged\n")), cx);
        c.save(cx);
    });
    settle(cx);
    cx.dispatch_action(commands::ContinueOperation);
    settle(cx);
    cx.dispatch_action(commands::Undo);
    settle(cx);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "merged\n"
    );
}

fn twins(dir: &Path) -> PathBuf {
    let root = branches(dir, false);
    let text = |x: &str| format!("{x}\n1\n2\n3\n4\n5\n6\n7\n8\n{x}\n");
    for (branch, x) in [("topic", "T"), ("main", "M")] {
        git(&root, &["switch", "-q", branch]);
        for name in ["twin.txt", "z.txt"] {
            std::fs::write(root.join(name), text(x)).unwrap();
        }
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", x]);
    }
    stop_on_conflict(&root, &["merge", "topic"]);
    root
}

#[gpui_kit::test]
fn a_choice_stays_with_its_own_of_two_identical_conflicts(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = twins(dir.path());
    // Both files fully conflict as add/add; make two separate regions.
    let region = "<<<<<<< HEAD\nM\n=======\nT\n>>>>>>> topic\n";
    std::fs::write(root.join("twin.txt"), format!("{region}1\n2\n3\n{region}")).unwrap();
    let (workspace, cx) = open(cx, &root);
    let conflict = conflict_view(&workspace, cx);
    let kind = bonsai_git::ConflictKind::BothAdded;
    let show = |path: &str, cx: &mut VisualTestContext| {
        conflict.update(cx, |c, cx| c.show(path.into(), kind, cx));
        settle(cx);
    };
    show("twin.txt", cx);
    conflict.update(cx, |c, cx| {
        c.resolve(1, Some(bonsai_git::Resolution::Theirs), cx);
    });
    show("z.txt", cx);
    show("twin.txt", cx);
    conflict.update(cx, crate::conflict_view::ConflictView::save);
    settle(cx);
    assert!(
        std::fs::read_to_string(root.join("twin.txt"))
            .unwrap()
            .starts_with("<<<<<<<")
    );
}

#[gpui_kit::test]
fn choices_survive_a_file_that_is_empty_for_a_moment(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), true);
    stop_on_conflict(&root, &["merge", "topic"]);
    let (workspace, cx) = open(cx, &root);
    let conflict = conflict_view(&workspace, cx);
    conflict.update(cx, |c, cx| {
        c.resolve(0, Some(by_hand("an hour of typing\n")), cx);
    });
    let text = std::fs::read(root.join("a.txt")).unwrap();
    std::fs::write(root.join("a.txt"), "").unwrap();
    cx.dispatch_action(commands::Refresh);
    settle(cx);
    std::fs::write(root.join("a.txt"), text).unwrap();
    cx.dispatch_action(commands::Refresh);
    settle(cx);
    conflict.read_with(cx, |c, _| {
        assert_eq!(c.resolutions(), [Some(by_hand("an hour of typing\n"))]);
    });
}

#[gpui_kit::test]
fn merging_several_takes_branches_and_not_tags_of_their_names(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    git(&root, &["tag", "topic", "main"]);
    let (workspace, cx) = open(cx, &root);
    let refs = workspace.read_with(cx, |w, _| w.active_refs().unwrap());
    refs.update(cx, |r, cx| {
        r.merge_several(None, cx);
        r.choose_for_merge("refs/heads/topic", true, cx);
    });
    cx.update(|window, cx| refs.update(cx, |r, cx| r.confirm(window, cx)));
    settle(cx);
    assert!(root.join("t.txt").exists());
}

#[gpui_kit::test]
fn unstage_all_works_during_a_bisect(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    git(&root, &["bisect", "start"]);
    std::fs::write(root.join("a.txt"), "x\n").unwrap();
    git(&root, &["add", "a.txt"]);
    let (_workspace, cx) = open(cx, &root);
    cx.dispatch_action(commands::UnstageAll);
    settle(cx);
    assert_eq!(git(&root, &["diff", "--cached", "--name-only"]), "");
}

#[gpui_kit::test]
fn undo_leaves_the_next_stop_of_a_rebase_alone(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = rebase_with_two_stops(dir.path());
    let (workspace, cx) = open(cx, &root);
    let conflict = conflict_view(&workspace, cx);
    // resolve stop 1, go on to stop 2, press Undo
    conflict.update(cx, |c, cx| {
        c.resolve(0, Some(bonsai_git::Resolution::Ours), cx);
        c.save(cx);
    });
    settle(cx);
    cx.dispatch_action(commands::ContinueOperation);
    settle(cx);
    let before = std::fs::read_to_string(root.join("a.txt")).unwrap();
    cx.dispatch_action(commands::Undo);
    settle(cx);
    assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), before);
}

#[gpui_kit::test]
fn hard_reset_out_of_a_merge_can_be_undone(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), true);
    stop_on_conflict(&root, &["merge", "topic"]);
    std::fs::write(root.join("a.txt"), "merged by hand\n").unwrap();
    let (workspace, cx) = open(cx, &root);
    let refs = workspace.read_with(cx, |w, _| w.active_refs().unwrap());
    refs.update(cx, |r, cx| {
        r.reset("HEAD".into(), bonsai_git::ResetMode::Hard, cx);
    });
    settle(cx);
    let model = workspace.read_with(cx, |w, _| w.active_model().unwrap().clone());
    model.read_with(cx, |m, _| eprintln!("undo offered: {:?}", m.undo_name()));
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "main\n"
    );
    cx.dispatch_action(commands::Undo);
    settle(cx);
    model.read_with(cx, |m, _| eprintln!("after undo: {:?}", m.undo_name()));
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "merged by hand\n"
    );
}

#[gpui_kit::test]
fn undo_is_not_stuck_after_a_terminal_commit(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), false);
    std::fs::write(root.join("n.txt"), "n\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "n"]);
    std::fs::write(root.join("a.txt"), "stashed\n").unwrap();
    git(&root, &["stash"]);
    std::fs::write(root.join("a.txt"), "moved on\n").unwrap();
    git(&root, &["commit", "-qam", "moved on"]);
    std::fs::write(root.join("n.txt"), "precious\n").unwrap();
    let (workspace, cx) = open(cx, &root);
    let model = workspace.read_with(cx, |w, _| w.active_model().unwrap().clone());
    model.update(cx, |m, cx| {
        m.run_with(
            "Discard n.txt",
            crate::repository::UndoHints {
                backup: vec!["n.txt".into()],
                ..Default::default()
            },
            |r| r.discard(&["n.txt".into()]),
            cx,
        );
    });
    settle(cx);
    stop_on_conflict(&root, &["stash", "pop"]);
    cx.dispatch_action(commands::Refresh);
    settle(cx);
    let conflict = conflict_view(&workspace, cx);
    conflict.update(cx, |c, cx| {
        c.show("a.txt".into(), bonsai_git::ConflictKind::BothModified, cx);
    });
    settle(cx);
    conflict.update(cx, |c, cx| {
        c.resolve(0, Some(by_hand("both\n")), cx);
        c.save(cx);
    });
    settle(cx);
    model.read_with(cx, |m, _| eprintln!("undo: {:?}", m.undo_name()));
    git(&root, &["commit", "-qam", "from a terminal"]);
    cx.dispatch_action(commands::Refresh);
    settle(cx);
    for _ in 0..3 {
        cx.dispatch_action(commands::Undo);
        settle(cx);
        model.read_with(cx, |m, _| eprintln!("undo: {:?}", m.undo_name()));
    }
    assert_eq!(
        std::fs::read_to_string(root.join("n.txt")).unwrap(),
        "precious\n"
    );
}

#[gpui_kit::test]
fn stash_conflict_after_a_finished_rebase_can_be_undone(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), true);
    // A rebase that stopped on a conflict, and finished.
    stop_on_conflict(&root, &["rebase", "topic"]);
    std::fs::write(root.join("a.txt"), "rebased\n").unwrap();
    git(&root, &["add", "a.txt"]);
    git(&root, &["-c", "core.editor=true", "rebase", "--continue"]);
    std::fs::write(root.join("a.txt"), "stashed\n").unwrap();
    git(&root, &["stash"]);
    std::fs::write(root.join("a.txt"), "moved on\n").unwrap();
    git(&root, &["commit", "-qam", "moved on"]);
    stop_on_conflict(&root, &["stash", "pop"]);
    std::fs::write(root.join("a.txt"), "merged by hand\n").unwrap();
    let (workspace, cx) = open(cx, &root);
    let model = workspace.read_with(cx, |w, _| w.active_model().unwrap().clone());
    model.read_with(cx, |m, _| assert_eq!(m.snapshot().unwrap().operation, None));
    let conflict = conflict_view(&workspace, cx);
    conflict.update(cx, |c, cx| {
        c.show("a.txt".into(), bonsai_git::ConflictKind::BothModified, cx);
    });
    settle(cx);
    conflict.update(cx, |c, cx| c.take_side(bonsai_git::Side::Ours, cx));
    settle(cx);
    std::fs::write(root.join("new.txt"), "x").unwrap();
    cx.dispatch_action(commands::Refresh);
    settle(cx);
    cx.dispatch_action(commands::Undo);
    settle(cx);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "merged by hand\n"
    );
}

fn undo_keep_both_lines(cx: &mut TestAppContext, finish: bool) {
    let dir = tempfile::tempdir().unwrap();
    let root = branches(dir.path(), true);
    stop_on_conflict(&root, &["merge", "topic"]);
    let before = std::fs::read_to_string(root.join("a.txt")).unwrap();
    let (workspace, cx) = open(cx, &root);
    let changes = workspace.read_with(cx, |w, _| w.tabs[w.active].changes.clone());
    changes.update(cx, |c, cx| {
        c.set_merge_rule("a.txt".into(), Some(bonsai_git::MergeRule::Union), cx);
    });
    settle(cx);
    let merged = std::fs::read_to_string(root.join("a.txt")).unwrap();
    if finish {
        cx.dispatch_action(commands::ContinueOperation);
        settle(cx);
    }
    cx.dispatch_action(commands::Undo);
    settle(cx);
    let now = std::fs::read_to_string(root.join("a.txt")).unwrap();
    let status = git(&root, &["status", "--porcelain"]);
    if finish {
        assert_eq!(now, merged);
    } else {
        assert_eq!(now, before);
        assert!(status.contains("UU a.txt"), "{status}");
    }
}

#[gpui_kit::test]
fn undoing_keep_both_lines_brings_the_conflict_back(cx: &mut TestAppContext) {
    undo_keep_both_lines(cx, false);
}

#[gpui_kit::test]
fn undoing_keep_both_lines_after_the_merge(cx: &mut TestAppContext) {
    undo_keep_both_lines(cx, true);
}
