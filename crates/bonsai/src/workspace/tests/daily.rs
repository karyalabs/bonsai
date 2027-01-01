//! The daily loop's commands, run the way a person does: by key, and from
//! the palette's actions.

use std::path::Path;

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
fn branches(dir: &Path, clash: bool) -> std::path::PathBuf {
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
