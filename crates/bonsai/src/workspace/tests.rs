use bonsai_git::{Git, Repository};
use gpui_kit::{TestAppContext, VisualTestContext};

use super::{Section, Workspace};
use crate::{commands, session::Session};

fn repository(parent: &std::path::Path, name: &str) -> std::path::PathBuf {
    let path = parent.join(name);
    Repository::init(&Git::locate(None).unwrap(), &path, Some("main")).unwrap();
    path
}

fn setup(
    cx: &mut TestAppContext,
    session: Session,
    session_path: Option<std::path::PathBuf>,
) -> (gpui_kit::Entity<Workspace>, &mut VisualTestContext) {
    cx.update(|cx| {
        crate::ui::theme::init(cx);
        commands::install(cx);
    });
    let (workspace, cx) =
        cx.add_window_view(|window, cx| Workspace::new(session, session_path, false, window, cx));
    cx.run_until_parked();
    (workspace, cx)
}

#[test]
fn shortcut_sentences_use_the_platforms_notation() {
    use gpui_kit::OperatingSystem;
    assert_eq!(
        super::shortcut_sentence("secondary-k", "does everything", OperatingSystem::Mac).as_ref(),
        "⌘K does everything"
    );
    assert_eq!(
        super::shortcut_sentence("secondary-z", "undoes Git", OperatingSystem::Linux).as_ref(),
        "Ctrl+Z undoes Git"
    );
    assert_eq!(
        super::shortcut_sentence("secondary-k", "does everything", OperatingSystem::Windows)
            .as_ref(),
        "Ctrl+K does everything"
    );
}

#[gpui_kit::test]
fn opens_tabs_once_and_saves_them(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let alpha = repository(dir.path(), "alpha");
    let beta = repository(dir.path(), "beta");
    let session_path = dir.path().join("session.json");
    let (workspace, cx) = setup(cx, Session::default(), Some(session_path.clone()));

    workspace.update(cx, |workspace, cx| {
        workspace.open_path(&alpha, true, cx).unwrap();
        workspace.open_path(&beta.join("."), true, cx).unwrap();
        workspace.open_path(&alpha, true, cx).unwrap();
        workspace.sync_session_tabs(cx);
    });
    workspace.read_with(cx, |workspace, _| {
        assert_eq!(workspace.tab_titles(), ["alpha", "beta"]);
        assert_eq!(
            workspace.active_index(),
            0,
            "reopening switches to the existing tab"
        );
    });
    let saved = Session::load(&session_path);
    assert_eq!(saved.tabs.len(), 2);
    assert_eq!(saved.active_tab, 0);
}

#[gpui_kit::test]
fn a_tabs_menu_moves_and_closes_tabs(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let names = ["alpha", "beta", "gamma", "delta"];
    let paths: Vec<_> = names.iter().map(|n| repository(dir.path(), n)).collect();
    let session_path = dir.path().join("session.json");
    let (workspace, cx) = setup(cx, Session::default(), Some(session_path.clone()));
    workspace.update(cx, |workspace, cx| {
        for path in &paths {
            workspace.open_path(path, true, cx).unwrap();
        }
        workspace.select_tab(1, cx);
        assert_eq!(workspace.tab_menu_items(0, cx).len(), 10);
        assert_eq!(workspace.tab_menu_items(9, cx).len(), 0, "no such tab");

        // Moving keeps beta selected wherever it goes.
        workspace.move_tab(1, 3, cx);
        assert_eq!(workspace.tab_titles(), ["alpha", "gamma", "delta", "beta"]);
        assert_eq!(workspace.active_index(), 3);
        workspace.move_tab(0, 1, cx);
        assert_eq!(workspace.tab_titles(), ["gamma", "alpha", "delta", "beta"]);
        assert_eq!(workspace.active_index(), 3);

        workspace.close_tabs_except(1, true, cx);
        assert_eq!(workspace.tab_titles(), ["gamma", "alpha"]);
        assert_eq!(workspace.active_index(), 1, "the kept tab takes over");
        workspace.close_tabs_except(0, false, cx);
        assert_eq!(workspace.tab_titles(), ["gamma"]);
        assert_eq!(workspace.active_index(), 0);
    });
    // Compare names: macOS saves temp paths through /private.
    let saved = Session::load(&session_path).tabs;
    assert_eq!(saved.len(), 1);
    assert!(saved[0].ends_with("gamma"), "{saved:?}");
}

#[gpui_kit::test]
fn restores_tabs_and_skips_missing_ones(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let alpha = repository(dir.path(), "alpha");
    let beta = repository(dir.path(), "beta");
    let session = Session {
        tabs: vec![alpha, dir.path().join("gone"), beta],
        active_tab: 1,
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);
    workspace.read_with(cx, |workspace, _| {
        assert_eq!(workspace.tab_titles(), ["alpha", "beta"]);
        assert_eq!(workspace.active_index(), 1);
    });
}

#[gpui_kit::test]
fn keyboard_commands_switch_tabs_sections_and_close(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let session = Session {
        tabs: vec![
            repository(dir.path(), "a"),
            repository(dir.path(), "b"),
            repository(dir.path(), "c"),
        ],
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);

    cx.dispatch_action(commands::NextTab);
    cx.dispatch_action(commands::NextTab);
    workspace.read_with(cx, |w, _| assert_eq!(w.active_index(), 2));
    cx.dispatch_action(commands::NextTab);
    workspace.read_with(cx, |w, _| assert_eq!(w.active_index(), 0, "wraps around"));
    cx.dispatch_action(commands::PreviousTab);
    workspace.read_with(cx, |w, _| assert_eq!(w.active_index(), 2));

    cx.dispatch_action(commands::ShowHistory);
    workspace.read_with(cx, |w, _| assert_eq!(w.section(), Section::History));

    cx.dispatch_action(commands::ToggleSidebar);
    workspace.read_with(cx, |w, _| assert!(!w.session().sidebar_open));

    cx.dispatch_action(commands::CloseTab);
    workspace.read_with(cx, |w, _| {
        assert_eq!(w.tab_titles(), ["a", "b"]);
        assert_eq!(w.active_index(), 1);
    });
}

#[gpui_kit::test]
fn files_lists_tracked_files_shows_one_and_offers_its_actions(cx: &mut TestAppContext) {
    use crate::files::{Content, FilesEvent};
    let dir = tempfile::tempdir().unwrap();
    let path = repository(dir.path(), "engine");
    let git = |args: &[&str]| {
        let git = Git::locate(None).unwrap();
        git.run(&git.command(args.iter().copied()).cwd(&path))
            .unwrap();
    };
    std::fs::create_dir_all(path.join("src")).unwrap();
    std::fs::write(path.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(path.join(".env"), "TOKEN=1\n").unwrap();
    git(&["add", "--all"]);
    std::fs::write(path.join("untracked.txt"), "no\n").unwrap();
    let session = Session {
        tabs: vec![path.clone()],
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);

    cx.dispatch_action(commands::ShowFiles);
    cx.run_until_parked();
    let files = workspace.read_with(cx, |w, _| {
        assert_eq!(w.section(), Section::Files);
        w.files_view().unwrap()
    });
    files.read_with(cx, |files, _| {
        assert_eq!(
            files.paths(),
            [".env", "src/main.rs"].map(std::path::PathBuf::from)
        );
    });

    files.update(cx, |files, cx| {
        files.reveal(std::path::Path::new("src/main.rs"), cx);
    });
    cx.run_until_parked();
    files.read_with(cx, |files, _| match files.content() {
        Some(Content::Text { lines, .. }) => assert_eq!(lines.as_slice(), ["fn main() {}"]),
        _ => panic!("shows the text"),
    });
    files.update(cx, crate::files::FilesView::toggle_blame);
    files.read_with(cx, |files, _| assert!(files.blame_view().is_some()));

    files.update(cx, |_, cx| {
        cx.emit(FilesEvent::History("src/main.rs".into()));
    });
    cx.run_until_parked();
    workspace.read_with(cx, |w, _| assert_eq!(w.section(), Section::History));

    files.update(cx, |_, cx| cx.emit(FilesEvent::Purge(".env".into())));
    cx.run_until_parked();
    workspace.read_with(cx, |w, _| assert!(w.purge.is_some(), "opens Purge"));

    files.update(cx, |files, cx| files.stop_tracking(".env".into(), cx));
    cx.run_until_parked();
    files.read_with(cx, |files, _| {
        assert_eq!(files.paths(), [std::path::PathBuf::from("src/main.rs")]);
    });
    assert!(path.join(".env").exists(), "keeps the file");
}

#[gpui_kit::test]
fn files_shows_the_last_change_of_each_file_and_folder(cx: &mut TestAppContext) {
    use crate::files::FilesEvent;
    let dir = tempfile::tempdir().unwrap();
    let path = repository(dir.path(), "engine");
    let git = |args: &[&str]| {
        let git = Git::locate(None).unwrap();
        let mut full = vec!["-c", "user.name=Ada", "-c", "user.email=ada@example.com"];
        full.extend_from_slice(args);
        git.run(&git.command(full).cwd(&path)).unwrap();
    };
    std::fs::create_dir_all(path.join("src")).unwrap();
    std::fs::write(path.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(path.join("README.md"), "hi\n").unwrap();
    git(&["add", "--all"]);
    git(&["commit", "-qm", "Start the engine"]);
    std::fs::write(path.join("README.md"), "hello\n").unwrap();
    git(&["commit", "-qam", "Say hello"]);
    let session = Session {
        tabs: vec![path.clone()],
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);

    cx.dispatch_action(commands::ShowFiles);
    cx.run_until_parked();
    let files = workspace.read_with(cx, |w, _| w.files_view().unwrap());
    let commit = files.read_with(cx, |files, _| {
        let summary = |p: &str| {
            files
                .last_change(std::path::Path::new(p))
                .map(|change| change.summary.clone())
        };
        assert_eq!(summary("src/main.rs").as_deref(), Some("Start the engine"));
        assert_eq!(summary("src/").as_deref(), Some("Start the engine"));
        assert_eq!(summary("README.md").as_deref(), Some("Say hello"));
        files
            .last_change(std::path::Path::new("README.md"))
            .unwrap()
            .commit
            .clone()
    });

    // A new commit: only it is walked, and the rest stay.
    std::fs::write(path.join("src/main.rs"), "fn main() { go() }\n").unwrap();
    git(&["commit", "-qam", "Go"]);
    let model = workspace.read_with(cx, |w, _| w.active_model().unwrap().clone());
    model.update(cx, crate::repository::RepositoryModel::refresh);
    cx.run_until_parked();
    files.read_with(cx, |files, _| {
        let summary = |p: &str| {
            files
                .last_change(std::path::Path::new(p))
                .map(|change| change.summary.clone())
        };
        assert_eq!(summary("src/main.rs").as_deref(), Some("Go"));
        assert_eq!(summary("src/").as_deref(), Some("Go"));
        assert_eq!(summary("README.md").as_deref(), Some("Say hello"));
    });

    // Clicking it shows the commit in History.
    files.update(cx, |_, cx| cx.emit(FilesEvent::ShowCommit(commit)));
    cx.run_until_parked();
    workspace.read_with(cx, |w, _| assert_eq!(w.section(), Section::History));
}

#[gpui_kit::test]
fn files_browses_a_commit_from_history(cx: &mut TestAppContext) {
    use crate::files::Content;
    let dir = tempfile::tempdir().unwrap();
    let path = repository(dir.path(), "engine");
    let git = |args: &[&str]| {
        let git = Git::locate(None).unwrap();
        git.run(&git.command(args.iter().copied()).cwd(&path))
            .unwrap()
            .stdout_lossy()
    };
    for (key, value) in [
        ("user.name", "Ada Lovelace"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        git(&["config", key, value]);
    }
    std::fs::write(path.join("notes.md"), "first\n").unwrap();
    git(&["add", "--all"]);
    git(&["commit", "-qm", "first"]);
    let first = git(&["rev-parse", "HEAD"]).trim().to_owned();
    git(&["rm", "-q", "notes.md"]);
    std::fs::write(path.join("later.md"), "later\n").unwrap();
    git(&["add", "--all"]);
    git(&["commit", "-qm", "second"]);
    let session = Session {
        tabs: vec![path.clone()],
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);

    workspace.update(cx, |w, cx| {
        w.browse_files(&bonsai_git::Oid::new(first.clone()), cx);
    });
    cx.run_until_parked();
    let files = workspace.read_with(cx, |w, _| {
        assert_eq!(w.section(), Section::Files);
        w.files_view().unwrap()
    });
    files.read_with(cx, |files, _| {
        assert_eq!(files.revision().unwrap().label.as_ref(), &first[..7]);
        assert_eq!(files.paths(), [std::path::PathBuf::from("notes.md")]);
    });
    files.update(cx, |files, cx| {
        files.reveal(std::path::Path::new("notes.md"), cx);
    });
    cx.run_until_parked();
    files.read_with(cx, |files, _| match files.content() {
        Some(Content::Text { lines, .. }) => assert_eq!(lines.as_slice(), ["first"]),
        _ => panic!("shows the committed text, not the work tree"),
    });

    // Restore This Version brings the deleted file back into the work tree.
    files.update(cx, |files, cx| {
        files.restore(first.clone(), "notes.md".into(), cx);
    });
    cx.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(path.join("notes.md")).unwrap(),
        "first\n"
    );
    std::fs::remove_file(path.join("notes.md")).unwrap();

    files.update(cx, |files, cx| files.set_revision(None, cx));
    cx.run_until_parked();
    files.read_with(cx, |files, _| {
        assert_eq!(files.paths(), [std::path::PathBuf::from("later.md")]);
        assert!(matches!(files.content(), Some(Content::Missing)));
    });
}

#[gpui_kit::test]
fn history_compares_two_chosen_commits(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = repository(dir.path(), "engine");
    let git = |args: &[&str]| {
        let git = Git::locate(None).unwrap();
        git.run(&git.command(args.iter().copied()).cwd(&path))
            .unwrap()
            .stdout_lossy()
            .trim()
            .to_owned()
    };
    for (key, value) in [
        ("user.name", "Ada Lovelace"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        git(&["config", key, value]);
    }
    git(&["commit", "-q", "--allow-empty", "-m", "older"]);
    let older = bonsai_git::Oid::new(git(&["rev-parse", "HEAD"]));
    git(&["commit", "-q", "--allow-empty", "-m", "newer"]);
    let newer = bonsai_git::Oid::new(git(&["rev-parse", "HEAD"]));
    let session = Session {
        tabs: vec![path.clone()],
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);
    cx.run_until_parked();

    let history = workspace.read_with(cx, |w, _| w.history_view().unwrap());
    history.update(cx, |_, cx| {
        cx.emit(crate::history::HistoryEvent::Compare(
            older.clone(),
            newer.clone(),
        ));
    });
    cx.run_until_parked();
    let compare = workspace.read_with(cx, |w, _| {
        assert_eq!(w.section(), Section::Compare);
        w.compare_view().unwrap()
    });
    compare.read_with(cx, |compare, _| {
        assert_eq!(compare.base(), Some(older.short()));
        assert_eq!(compare.head(), Some(newer.short()));
    });
}

#[gpui_kit::test]
fn history_follows_only_first_parents_when_asked(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = repository(dir.path(), "engine");
    let git = |args: &[&str]| {
        let git = Git::locate(None).unwrap();
        git.run(&git.command(args.iter().copied()).cwd(&path))
            .unwrap();
    };
    for (key, value) in [
        ("user.name", "Ada Lovelace"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        git(&["config", key, value]);
    }
    git(&["commit", "-q", "--allow-empty", "-m", "base"]);
    git(&["switch", "-qc", "feature"]);
    git(&["commit", "-q", "--allow-empty", "-m", "feature work"]);
    git(&["switch", "-q", "main"]);
    git(&["merge", "-q", "--no-ff", "-m", "Merge feature", "feature"]);
    let session = Session {
        tabs: vec![path.clone()],
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);
    let history = workspace.read_with(cx, |w, _| w.history_view().unwrap());
    let summaries = |cx: &mut VisualTestContext| {
        history.read_with(cx, |history, _| {
            history
                .commits()
                .iter()
                .map(|c| c.summary.clone())
                .collect::<Vec<_>>()
        })
    };
    // Every branch still lists the feature branch's own tip.
    history.update(cx, |history, cx| history.set_first_parent(true, cx));
    cx.run_until_parked();
    assert_eq!(summaries(cx), ["Merge feature", "feature work", "base"]);
    history.update(cx, |history, cx| {
        history.set_scope(crate::history::HistoryScope::Current, cx);
    });
    cx.run_until_parked();
    assert_eq!(summaries(cx), ["Merge feature", "base"]);

    history.update(cx, |history, cx| history.set_first_parent(false, cx));
    cx.run_until_parked();
    assert_eq!(summaries(cx).len(), 3);
}

#[gpui_kit::test]
fn splitting_a_commit_shows_its_changes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = repository(dir.path(), "engine");
    let git = |args: &[&str]| {
        let git = Git::locate(None).unwrap();
        git.run(&git.command(args.iter().copied()).cwd(&path))
            .unwrap()
            .stdout_lossy()
            .trim()
            .to_owned()
    };
    for (key, value) in [
        ("user.name", "Ada Lovelace"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        git(&["config", key, value]);
    }
    git(&["commit", "-q", "--allow-empty", "-m", "base"]);
    std::fs::write(path.join("a.txt"), "a\n").unwrap();
    std::fs::write(path.join("b.txt"), "b\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "a and b"]);
    let both = bonsai_git::Oid::new(git(&["rev-parse", "HEAD"]));
    git(&["commit", "-q", "--allow-empty", "-m", "later"]);
    let session = Session {
        tabs: vec![path.clone()],
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);
    let history = workspace.read_with(cx, |w, _| w.history_view().unwrap());
    history.update(cx, |history, cx| history.split(both, cx));
    cx.run_until_parked();
    workspace.read_with(cx, |w, _| assert_eq!(w.section(), Section::Changes));
    assert_eq!(git(&["log", "-1", "--format=%s"]), "base");
    assert_eq!(git(&["status", "--porcelain"]), "?? a.txt\n?? b.txt");
}

#[gpui_kit::test]
fn the_command_palette_opens(cx: &mut TestAppContext) {
    let (workspace, cx) = setup(cx, Session::default(), None);
    cx.dispatch_action(commands::ShowCommandPalette);
    cx.run_until_parked();
    workspace.read_with(cx, |w, _| assert!(w.palette.is_open()));
}

#[test]
fn every_palette_command_is_handled_by_the_workspace() {
    // Quit is handled by the app; everything else must have a listener in
    // `Workspace::render`. Keep this list in step with the `on_action` calls.
    let handled = [
        "file.open",
        "file.new",
        "app.accounts",
        "app.settings",
        "repository.terminal",
        "repository.open-web",
        "file.clone",
        "file.new-tab",
        "file.close-tab",
        "window.next-tab",
        "window.previous-tab",
        "view.command-palette",
        "view.toggle-sidebar",
        "view.tools",
        "view.changes",
        "view.history",
        "view.files",
        "view.go-to-file",
        "view.compare",
        "view.reflog",
        "view.insights",
        "view.activity",
        "view.pull-requests",
        "view.issues",
        "view.runs",
        "view.releases",
        "view.inbox",
        "repository.refresh",
        "repository.commit",
        "repository.commit-push",
        "repository.absorb",
        "repository.fetch",
        "repository.pull",
        "repository.push",
        "repository.purge",
        "repository.fix-authors",
        "repository.move-into-lfs",
        "repository.scan-history",
        "edit.undo",
        "repository.settings",
        "repository.git-settings",
        "repository.check-connection",
        "repository.clean-up-branches",
        "repository.remove-ignored",
        "repository.restore-deleted",
        "repository.lost-files",
        "repository.local-history",
        "repository.learn-resolutions",
        "repository.readable-diffs",
        "repository.conflict-forecast",
        "repository.export-rules",
        "repository.prepare-offline",
        "repository.test-commits",
        "repository.find-duplicates",
        "repository.branch-versions",
        "repository.since-last-look",
        "repository.check-hooks",
        "repository.optimize",
        "repository.check",
        "repository.git-flow",
        "repository.apply-patch",
        "repository.save-bundle",
        "repository.anonymized-copy",
        "repository.request-pull",
        "repository.review-resolution",
        "app.fetch-all",
        "app.only-here",
        "repository.save-bundle-since",
        "repository.fetch-bundle",
        "repository.split-folder",
        "repository.last-pull",
        "repository.sync-tags",
        "edit.redo",
        "repository.bisect",
        "repository.add-submodule",
        "repository.subtrees",
        "repository.publish",
        "repository.create-pull-request",
        "repository.new-issue",
        "repository.fork",
        "repository.stash",
        "repository.switch-branch",
        "repository.switch-previous-branch",
        "repository.new-branch",
        "app.about",
        "app.check-updates",
        "help.shortcuts",
        "help.release-notes",
        "window.minimize",
        "window.zoom",
        "window.full-screen",
        "repository.reveal",
        "repository.editor",
        "repository.copy-path",
        "file.clear-recents",
    ];
    // The app handles these itself (lib.rs), with or without a window.
    let app = [
        "app.quit",
        "app.hide",
        "app.hide-others",
        "app.show-all",
        "help.report-issue",
    ];
    for command in commands::COMMANDS {
        assert!(
            app.contains(&command.id) || handled.contains(&command.id),
            "{} has no handler",
            command.id
        );
    }
}

#[gpui_kit::test]
fn opening_remembers_recents_and_new_tab_shows_welcome(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let alpha = repository(dir.path(), "alpha");
    let beta = repository(dir.path(), "beta");
    let session_path = dir.path().join("session.json");
    let (workspace, cx) = setup(cx, Session::default(), Some(session_path.clone()));

    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(&[alpha.clone(), beta.clone()], cx);
    });
    let saved = Session::load(&session_path);
    assert_eq!(saved.recents.len(), 2);
    assert!(saved.recents[0].ends_with("beta"));

    cx.dispatch_action(commands::ShowWelcome);
    workspace.read_with(cx, |workspace, _| assert!(workspace.is_showing_welcome()));
    workspace.update(cx, |workspace, cx| workspace.open_recent(&alpha, cx));
    workspace.read_with(cx, |workspace, _| {
        assert!(!workspace.is_showing_welcome());
        assert_eq!(workspace.active_index(), 0);
    });
    assert!(Session::load(&session_path).recents[0].ends_with("alpha"));

    workspace.update(cx, |workspace, cx| {
        workspace.forget_recent(&saved.recents[0], cx);
    });
    assert_eq!(Session::load(&session_path).recents.len(), 1);
}

#[gpui_kit::test]
fn clones_from_a_url_and_opens_the_result(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let source = repository(dir.path(), "source");
    let git = Git::locate(None).unwrap();
    std::fs::write(source.join("README.md"), "hello\n").unwrap();
    for args in [
        vec!["add", "."],
        vec![
            "-c",
            "user.name=B",
            "-c",
            "user.email=b@example.com",
            "commit",
            "-qm",
            "first",
        ],
    ] {
        git.run(&git.command(args).cwd(&source)).unwrap();
    }
    let parent = dir.path().join("clones");
    std::fs::create_dir(&parent).unwrap();
    let session = Session {
        clone_parent: Some(parent.clone()),
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);

    cx.dispatch_action(commands::CloneRepository);
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.clone_dialog().cloned().unwrap()
    });
    let url = format!("file://{}", source.display());
    cx.update(|window, cx| dialog.update(cx, |dialog, cx| dialog.set_url(&url, window, cx)));
    let destination = dialog
        .read_with(cx, super::clone::CloneDialog::destination)
        .unwrap();
    assert_eq!(destination, parent.join("source"));
    // Told to start from a bundle Git can't read: it downloads everything,
    // and says so.
    let bundle_uri = Git::locate(None).unwrap().version() >= bonsai_git::CLONE_BUNDLE_URI_SINCE;
    if bundle_uri {
        let missing = dir.path().join("missing.bundle");
        dialog.update(cx, |dialog, cx| {
            dialog.set_options(
                bonsai_git::CloneOptions {
                    start_from: Some(missing.to_string_lossy().into_owned()),
                    ..bonsai_git::CloneOptions::default()
                },
                cx,
            );
        });
    }

    dialog.update(cx, super::clone::CloneDialog::start);
    for _ in 0..200 {
        cx.run_until_parked();
        if workspace.read_with(cx, |workspace, _| workspace.tab_titles().len()) == 1 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    workspace.read_with(cx, |workspace, _| {
        assert_eq!(workspace.tab_titles(), ["source"]);
        assert!(workspace.clone_dialog().is_none());
    });
    assert!(parent.join("source/README.md").exists());
    workspace.read_with(cx, |w, cx| {
        assert_eq!(
            w.toasts.read(cx).contains("workspace.clone-bundle-unused"),
            bundle_uri
        );
    });
}

#[gpui_kit::test]
fn clone_checks_the_url_and_clones_the_chosen_branch_alone(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let source = repository(dir.path(), "source");
    let git = Git::locate(None).unwrap();
    for args in [
        vec![
            "-c",
            "user.name=B",
            "-c",
            "user.email=b@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "first",
        ],
        vec!["branch", "side"],
        vec!["tag", "v1"],
    ] {
        git.run(&git.command(args).cwd(&source)).unwrap();
    }
    let default = git
        .run(&git.command(["branch", "--show-current"]).cwd(&source))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned();
    let parent = dir.path().join("clones");
    std::fs::create_dir(&parent).unwrap();
    let session = Session {
        clone_parent: Some(parent.clone()),
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);
    cx.dispatch_action(commands::CloneRepository);
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.clone_dialog().cloned().unwrap()
    });

    // A missing repository says so.
    let missing = format!("file://{}", dir.path().join("missing").display());
    cx.update(|window, cx| dialog.update(cx, |dialog, cx| dialog.set_url(&missing, window, cx)));
    let wait = |cx: &mut gpui_kit::VisualTestContext,
                done: &dyn Fn(&super::clone::CloneDialog) -> bool| {
        for _ in 0..300 {
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(1));
            cx.run_until_parked();
            if dialog.read_with(cx, |dialog, _| done(dialog)) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("the check never finished");
    };
    wait(cx, &|dialog| dialog.check_error().is_some());
    let error = dialog.read_with(cx, |dialog, _| dialog.check_error().cloned().unwrap());
    assert_eq!(error, "No repository at that path.");
    // Nothing to clone there, so Clone waits.
    dialog.update(cx, super::clone::CloneDialog::start);
    assert!(!dialog.read_with(cx, |dialog, _| dialog.is_running()));

    let url = format!("file://{}", source.display());
    cx.update(|window, cx| dialog.update(cx, |dialog, cx| dialog.set_url(&url, window, cx)));
    wait(cx, &|dialog| dialog.remote_refs().is_some());
    let refs = dialog.read_with(cx, |dialog, _| dialog.remote_refs().cloned().unwrap());
    assert_eq!(refs.default_branch.as_deref(), Some(default.as_str()));
    assert!(refs.branches.contains(&"side".to_owned()));
    assert_eq!(refs.tags, ["v1"]);

    cx.update(|window, cx| {
        dialog.update(cx, |dialog, cx| {
            dialog.choose_branch("side", window, cx);
            dialog.set_options(
                bonsai_git::CloneOptions {
                    single_branch: true,
                    ..bonsai_git::CloneOptions::default()
                },
                cx,
            );
        });
    });
    dialog.update(cx, super::clone::CloneDialog::start);
    for _ in 0..200 {
        cx.run_until_parked();
        if workspace.read_with(cx, |workspace, _| workspace.tab_titles().len()) == 1 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let clone = parent.join("source");
    let current = git
        .run(&git.command(["branch", "--show-current"]).cwd(&clone))
        .unwrap()
        .stdout_lossy();
    assert_eq!(current.trim(), "side");
    let remotes = git
        .run(&git.command(["branch", "-r"]).cwd(&clone))
        .unwrap()
        .stdout_lossy();
    assert_eq!(remotes.trim(), "origin/side");
    // No bundle asked for, nothing to say about one.
    workspace.read_with(cx, |w, cx| {
        assert!(!w.toasts.read(cx).contains("workspace.clone-bundle-unused"));
    });
}

#[gpui_kit::test]
fn writes_a_note_on_a_commit(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "mill");
    let git = Git::locate(None).unwrap();
    for args in [
        vec!["config", "user.name", "Ada Lovelace"],
        vec!["config", "user.email", "ada@example.com"],
        vec!["commit", "-q", "--allow-empty", "-m", "Start"],
    ] {
        git.run(&git.command(args).cwd(&root)).unwrap();
    }
    let head = git
        .run(&git.command(["rev-parse", "HEAD"]).cwd(&root))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned();
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();
    let diff = workspace.read_with(cx, |w, _| w.tabs[w.active].diff.clone());
    let oid = bonsai_git::Oid::new(head);
    diff.update(cx, |diff, cx| {
        diff.show(
            Some(bonsai_git::DiffTarget::Commit(oid)),
            "Start".into(),
            cx,
        );
    });
    cx.run_until_parked();
    let notes = |cx: &mut gpui_kit::VisualTestContext| {
        diff.read_with(cx, |diff, _| diff.details().and_then(|d| d.notes.clone()))
    };
    assert_eq!(notes(cx), None);

    diff.update_in(cx, crate::diff_pane::DiffPane::start_note);
    assert_eq!(
        diff.read_with(cx, crate::diff_pane::DiffPane::note_draft),
        Some(String::new())
    );
    diff.update_in(cx, |diff, window, cx| {
        let (_, editor) = diff.note_editor.clone().unwrap();
        editor.update(cx, |editor, cx| {
            editor.set_value("Deployed to staging", window, cx);
        });
        diff.save_note(cx);
    });
    cx.run_until_parked();
    assert_eq!(notes(cx).as_deref(), Some("Deployed to staging"));

    // Emptying it removes it.
    diff.update_in(cx, |diff, window, cx| {
        diff.start_note(window, cx);
        let (_, editor) = diff.note_editor.clone().unwrap();
        editor.update(cx, |editor, cx| editor.set_value("", window, cx));
        diff.save_note(cx);
    });
    cx.run_until_parked();
    assert_eq!(notes(cx), None);
}

#[gpui_kit::test]
fn optimizes_the_repository_and_says_what_it_saved(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "mill");
    let git = Git::locate(None).unwrap();
    for i in 0..3 {
        std::fs::write(root.join(format!("f{i}.txt")), format!("file {i}\n")).unwrap();
        git.run(&git.command(["add", "."]).cwd(&root)).unwrap();
        git.run(
            &git.command([
                "-c",
                "user.name=Ada Lovelace",
                "-c",
                "user.email=ada@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "More",
            ])
            .cwd(&root),
        )
        .unwrap();
    }
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(commands::OptimizeRepository);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.optimize_dialog().cloned().unwrap()
    });
    let before = match dialog.read_with(cx, |dialog, _| dialog.status().clone()) {
        super::OptimizeStatus::Ready(stats) => stats,
        other => panic!("not measured: {other:?}"),
    };
    assert!(before.loose_objects > 0);
    assert!(before.worth_optimizing());
    dialog.update(cx, super::OptimizeDialog::optimize);
    cx.run_until_parked();
    match dialog.read_with(cx, |dialog, _| dialog.status().clone()) {
        super::OptimizeStatus::Finished(was, now) => {
            assert_eq!(was, before);
            assert_eq!(now.loose_objects, 0);
            assert_eq!(now.packs, 1);
        }
        other => panic!("not finished: {other:?}"),
    }
}

#[gpui_kit::test]
fn frees_what_only_the_recovery_history_keeps_once_asked(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "attic");
    let git = Git::locate(None).unwrap();
    let run = |args: &[&str]| {
        let mut full = vec![
            "-c",
            "user.name=Ada Lovelace",
            "-c",
            "user.email=ada@example.com",
            "-c",
            "commit.gpgsign=false",
        ];
        full.extend_from_slice(args);
        git.run(&git.command(full).cwd(&root)).unwrap();
    };
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "Start"]);
    // A big file that doesn't compress, committed and then reset away.
    let mut seed = 7u64;
    let noise: Vec<u8> = (0..200_000)
        .map(|_| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            seed.to_be_bytes()[0]
        })
        .collect();
    std::fs::write(root.join("big.bin"), noise).unwrap();
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "Big"]);
    run(&["reset", "-q", "--hard", "HEAD~1"]);

    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();
    // Something to undo, which can't be undone after.
    let model = workspace.read_with(cx, |w, _| w.active_model().unwrap().clone());
    model.update(cx, |model, cx| {
        model.run(
            "Create branch",
            |r| r.create_branch("spare", None, false),
            cx,
        );
    });
    cx.run_until_parked();
    assert!(model.read_with(cx, |model, _| model.undo_name().is_some()));
    cx.dispatch_action(commands::OptimizeRepository);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.optimize_dialog().cloned().unwrap()
    });
    let kept = dialog.read_with(cx, |dialog, _| dialog.usage().unwrap().reflog_only);
    assert!(kept > 150_000, "{kept}");
    let before = match dialog.read_with(cx, |dialog, _| dialog.status().clone()) {
        super::OptimizeStatus::Ready(stats) => stats,
        other => panic!("not measured: {other:?}"),
    };

    // Not without asking first.
    dialog.update(cx, super::OptimizeDialog::free_history);
    cx.run_until_parked();
    assert!(matches!(
        dialog.read_with(cx, |dialog, _| dialog.status().clone()),
        super::OptimizeStatus::Ready(_)
    ));

    dialog.update(cx, |dialog, cx| {
        dialog.set_confirm_free(true, cx);
        dialog.free_history(cx);
    });
    cx.run_until_parked();
    match dialog.read_with(cx, |dialog, _| dialog.status().clone()) {
        super::OptimizeStatus::Finished(was, now) => {
            assert_eq!(was, before);
            assert!(
                now.total_bytes() + 150_000 < was.total_bytes(),
                "{was:?} -> {now:?}"
            );
        }
        other => panic!("not finished: {other:?}"),
    }
    assert_eq!(
        dialog.read_with(cx, |dialog, _| dialog.usage().unwrap().reflog_only),
        0
    );
    assert!(model.read_with(cx, |model, _| model.undo_name().is_none()));
}

#[gpui_kit::test]
fn copies_the_pull_request_summary_of_a_pushed_branch(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "press");
    let origin = dir.path().join("origin.git");
    let git = Git::locate(None).unwrap();
    let run = |cwd: &std::path::Path, args: &[&str]| {
        let mut full = vec![
            "-c",
            "user.name=Ada Lovelace",
            "-c",
            "user.email=ada@example.com",
            "-c",
            "commit.gpgsign=false",
        ];
        full.extend_from_slice(args);
        git.run(&git.command(full).cwd(cwd)).unwrap();
    };
    run(
        dir.path(),
        &["init", "-q", "--bare", origin.to_str().unwrap()],
    );
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    run(&root, &["add", "."]);
    run(&root, &["commit", "-q", "-m", "Start"]);
    run(
        &root,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    run(&root, &["push", "-q", "-u", "origin", "main"]);
    run(&root, &["remote", "set-head", "origin", "main"]);
    run(&root, &["switch", "-q", "-c", "faster-press"]);
    std::fs::write(root.join("press.txt"), "faster\n").unwrap();
    run(&root, &["add", "."]);
    run(&root, &["commit", "-q", "-m", "Make the press faster"]);
    run(&root, &["push", "-q", "-u", "origin", "faster-press"]);

    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();
    cx.dispatch_action(commands::RequestPull);
    cx.run_until_parked();
    let text = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    assert!(
        text.contains("are available in the Git repository at:"),
        "{text}"
    );
    assert!(text.contains("faster-press"), "{text}");
    assert!(text.contains("Make the press faster"), "{text}");
}

#[gpui_kit::test]
fn checks_the_repository_for_damage(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "vault");
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(commands::CheckRepository);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.check_dialog().cloned().unwrap()
    });
    match dialog.read_with(cx, |dialog, _| dialog.status().clone()) {
        super::CheckStatus::Checked(check) => assert!(check.problems.is_empty(), "{check:?}"),
        other => panic!("not checked: {other:?}"),
    }
}

#[gpui_kit::test]
fn git_flow_sets_up_then_starts_a_feature(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "flow");
    let git = Git::locate(None).unwrap();
    git.run(
        &git.command([
            "-c",
            "user.name=Ada Lovelace",
            "-c",
            "user.email=ada@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "Start",
        ])
        .cwd(&root),
    )
    .unwrap();
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(commands::GitFlow);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.git_flow_dialog().cloned().unwrap()
    });
    assert_eq!(
        dialog.read_with(cx, |dialog, _| dialog.status().clone()),
        super::GitFlowStatus::SetUp
    );
    dialog.update(cx, super::GitFlowDialog::confirm);
    cx.run_until_parked();
    // Done closes the dialog; opening it again finds the settings.
    assert!(workspace.read_with(cx, |workspace, _| workspace.git_flow_dialog().is_none()));
    cx.dispatch_action(commands::GitFlow);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.git_flow_dialog().cloned().unwrap()
    });
    let super::GitFlowStatus::Ready(config) =
        dialog.read_with(cx, |dialog, _| dialog.status().clone())
    else {
        panic!("not set up");
    };
    assert_eq!(
        (config.main.as_str(), config.develop.as_str()),
        ("main", "develop")
    );
    assert_eq!(
        dialog.read_with(cx, super::GitFlowDialog::open_branches),
        Vec::new()
    );
}

#[gpui_kit::test]
fn cleans_up_merged_branches_in_one_undoable_step(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "mill");
    let git = Git::locate(None).unwrap();
    for args in [
        vec!["commit", "-q", "--allow-empty", "-m", "first"],
        vec!["branch", "done"],
        vec!["branch", "also-done"],
    ] {
        let mut full = vec![
            "-c",
            "user.name=Ada Lovelace",
            "-c",
            "user.email=ada@example.com",
            "-c",
            "commit.gpgsign=false",
        ];
        full.extend(args);
        git.run(&git.command(full).cwd(&root)).unwrap();
    }
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(commands::CleanUpBranches);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.clean_up_dialog().cloned().unwrap()
    });
    dialog.read_with(cx, |dialog, _| {
        let names: Vec<&str> = dialog.branches().iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["also-done", "done"]);
        assert_eq!(dialog.selected().len(), 2);
    });
    dialog.update(cx, |dialog, cx| dialog.toggle("done", cx));
    dialog.update(cx, super::clean_up::CleanUpDialog::delete);
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, _| {
        assert!(workspace.clean_up_dialog().is_none());
    });
    let branches = git
        .run(
            &git.command(["branch", "--format=%(refname:short)"])
                .cwd(&root),
        )
        .unwrap()
        .stdout_lossy();
    assert_eq!(branches, "done\nmain\n");
}

#[gpui_kit::test]
fn removes_ignored_folders_and_keeps_ignored_files_unless_chosen(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "mill");
    std::fs::write(root.join(".gitignore"), "target/\n.env\n").unwrap();
    std::fs::create_dir(root.join("target")).unwrap();
    std::fs::write(root.join("target/mill"), vec![0u8; 2048]).unwrap();
    std::fs::write(root.join(".env"), "TOKEN=1\n").unwrap();
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(commands::RemoveIgnoredFiles);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.remove_ignored_dialog().cloned().unwrap()
    });
    dialog.read_with(cx, |dialog, _| {
        let paths: Vec<&str> = dialog.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["target/", ".env"]);
        assert_eq!(dialog.selected().iter().collect::<Vec<_>>(), ["target/"]);
        assert_eq!(dialog.selected_bytes(), 2048);
    });
    dialog.update(cx, super::remove_ignored::RemoveIgnoredDialog::remove);
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, _| {
        assert!(workspace.remove_ignored_dialog().is_none());
    });
    assert!(!root.join("target").exists());
    assert!(root.join(".env").exists());
}

#[gpui_kit::test]
fn stops_tracking_files_the_ignore_rules_match(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "mill");
    let git = Git::locate(None).unwrap();
    std::fs::write(root.join("secrets.env"), "TOKEN=1\n").unwrap();
    std::fs::write(root.join("keep.log"), "on purpose\n").unwrap();
    git.run(&git.command(["add", "."]).cwd(&root)).unwrap();
    std::fs::write(root.join(".gitignore"), "*.env\n*.log\n").unwrap();
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(commands::RemoveIgnoredFiles);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.remove_ignored_dialog().cloned().unwrap()
    });
    dialog.read_with(cx, |dialog, _| {
        assert_eq!(dialog.tracked(), ["keep.log", "secrets.env"]);
    });
    // None start ticked: some are tracked on purpose.
    dialog.update(cx, |dialog, cx| dialog.toggle_untrack("secrets.env", cx));
    dialog.update(
        cx,
        super::remove_ignored::RemoveIgnoredDialog::stop_tracking,
    );
    cx.run_until_parked();
    let tracked = git
        .run(&git.command(["ls-files"]).cwd(&root))
        .unwrap()
        .stdout_lossy();
    assert_eq!(tracked, "keep.log\n");
    assert!(root.join("secrets.env").exists(), "keeps the file");
}

#[gpui_kit::test]
fn finds_a_deleted_file_and_restores_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "mill");
    let git = Git::locate(None).unwrap();
    std::fs::write(root.join("notes.md"), "first notes\n").unwrap();
    std::fs::write(root.join("plan.md"), "plan\n").unwrap();
    for args in [
        vec!["add", "."],
        vec!["commit", "-q", "-m", "Start"],
        vec!["rm", "-q", "notes.md", "plan.md"],
        vec!["commit", "-q", "-m", "Tidy up"],
    ] {
        let mut full = vec![
            "-c",
            "user.name=Ada Lovelace",
            "-c",
            "user.email=ada@example.com",
            "-c",
            "commit.gpgsign=false",
        ];
        full.extend(args);
        git.run(&git.command(full).cwd(&root)).unwrap();
    }
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(commands::RestoreDeletedFiles);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.restore_deleted_dialog().cloned().unwrap()
    });
    dialog.read_with(cx, |dialog, cx| {
        let mut paths: Vec<&str> = dialog.files().iter().map(|f| f.path.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(paths, ["notes.md", "plan.md"]);
        assert!(dialog.files().iter().all(|f| f.summary == "Tidy up"));
        assert_eq!(dialog.visible(cx).len(), 2);
        assert!(super::matches_filter(&dialog.files()[0], "TIDY"));
        assert!(!super::matches_filter(&dialog.files()[0], "tidy nothing"));
    });
    dialog.update(cx, |dialog, cx| dialog.toggle("notes.md", cx));
    dialog.update(cx, super::restore_deleted::RestoreDeletedDialog::restore);
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, _| {
        assert!(workspace.restore_deleted_dialog().is_none());
    });
    assert_eq!(
        std::fs::read_to_string(root.join("notes.md")).unwrap(),
        "first notes\n"
    );
    assert!(!root.join("plan.md").exists());
}

#[gpui_kit::test]
fn finds_a_file_a_reset_lost_and_saves_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "mill");
    let git = Git::locate(None).unwrap();
    std::fs::write(root.join("draft.md"), "never committed\n").unwrap();
    for args in [
        vec!["add", "draft.md"],
        vec!["write-tree"],
        vec!["reset", "-q", "--hard"],
    ] {
        git.run(&git.command(args).cwd(&root)).unwrap();
    }
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(commands::RecoverLostFiles);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.lost_files_dialog().cloned().unwrap()
    });
    let file = dialog.read_with(cx, |dialog, cx| {
        let files = dialog.files();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name.as_deref(), Some("draft.md"));
        assert_eq!(super::suggested_name(&files[0]), "draft.md");
        assert!(super::matches_lost_filter(&files[0], "NEVER draft"));
        assert!(!super::matches_lost_filter(&files[0], "missing"));
        assert_eq!(dialog.visible(cx).len(), 1);
        files[0].clone()
    });
    let saved = dir.path().join("saved.md");
    dialog.update(cx, |dialog, cx| dialog.save_to(&file, saved.clone(), cx));
    cx.run_until_parked();
    dialog.read_with(cx, |dialog, _| {
        assert_eq!(
            dialog.saved(&file),
            Some(&super::lost_files::Saved::To(saved.clone()))
        );
    });
    assert!(workspace.read_with(cx, |workspace, _| workspace.lost_files_dialog().is_some()));
    assert_eq!(
        std::fs::read_to_string(&saved).unwrap(),
        "never committed\n"
    );
}

#[gpui_kit::test]
fn lists_what_is_only_on_this_mac_across_repositories(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "mill");
    std::fs::write(root.join("draft.md"), "draft\n").unwrap();
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(commands::OnlyHere);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.only_here_dialog().cloned().unwrap()
    });
    dialog.read_with(cx, |dialog, _| {
        let at_risk = dialog.at_risk();
        assert_eq!(at_risk.len(), 1);
        let (path, super::RepositoryCheck::Checked(found)) = at_risk[0] else {
            panic!("{at_risk:?}");
        };
        assert_eq!(path, &root);
        assert!(!found.has_remote);
        assert_eq!(found.worktrees[0].untracked, 1);
    });
    dialog.update(cx, |_, cx| {
        cx.emit(super::OnlyHereEvent::Open(root.clone()));
    });
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, _| {
        assert!(workspace.only_here_dialog().is_some(), "stays open");
        assert_eq!(workspace.tabs.len(), 1, "the open tab is reused");
    });
}

#[gpui_kit::test]
fn creates_a_new_repository_with_starting_files_and_opens_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("projects");
    std::fs::create_dir(&parent).unwrap();
    let session = Session {
        clone_parent: Some(parent.clone()),
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);

    cx.dispatch_action(commands::NewRepository);
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.new_repo_dialog().cloned().unwrap()
    });
    dialog.read_with(cx, |dialog, cx| assert!(dialog.plan(cx).is_err()));
    cx.update(|window, cx| dialog.update(cx, |dialog, cx| dialog.set_name("mill", window, cx)));
    let plan = dialog
        .read_with(cx, super::new_repo::NewRepoDialog::plan)
        .unwrap();
    assert_eq!(plan.path, parent.join("mill"));
    assert_eq!(plan.branch.as_deref(), Some("main"));

    dialog.update(cx, super::new_repo::NewRepoDialog::create);
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, _| {
        assert_eq!(workspace.tab_titles(), ["mill"]);
        assert!(workspace.new_repo_dialog().is_none());
    });
    assert!(parent.join("mill/.gitignore").exists());
    assert!(parent.join("mill/README.md").exists());
}

#[gpui_kit::test]
fn a_failed_operation_offers_details_in_the_activity_log(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let session = Session {
        tabs: vec![repository(dir.path(), "a")],
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);
    let model = workspace.read_with(cx, |w, _| w.active_model().unwrap().clone());
    model.update(cx, |model, cx| {
        model.run(
            "Delete a missing branch",
            |repository| repository.delete_branch("missing", false),
            cx,
        );
    });
    cx.run_until_parked();
    workspace.read_with(cx, |w, cx| {
        assert!(w.message.is_some());
        assert_eq!(w.message_details, w.message);
        // The error shows as a toast, not a banner.
        assert_eq!(w.toasted, w.message);
        assert!(w.toasts.read(cx).contains("workspace.message"));
    });

    workspace.update(cx, Workspace::show_message_details);
    workspace.read_with(cx, |w, cx| {
        assert_eq!(w.section(), Section::Activity);
        let activity = w.tabs[w.active].activity.read(cx);
        assert!(activity.selected().is_some());
    });
    cx.dispatch_action(commands::ShowChanges);
    cx.dispatch_action(commands::ShowActivity);
    workspace.read_with(cx, |w, _| assert_eq!(w.section(), Section::Activity));
}

#[gpui_kit::test]
fn switch_branch_lists_the_branches_and_switches(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = repository(dir.path(), "a");
    let git = Git::locate(None).unwrap();
    let run = |args: &[&str]| {
        let mut full = vec![
            "-c",
            "user.name=Ada",
            "-c",
            "user.email=ada@example.com",
            "-c",
            "commit.gpgsign=false",
        ];
        full.extend_from_slice(args);
        git.run(&git.command(full).cwd(&path)).unwrap();
    };
    run(&["commit", "-q", "--allow-empty", "-m", "base"]);
    run(&["branch", "feature"]);
    let session = Session {
        tabs: vec![path.clone()],
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);
    cx.dispatch_action(commands::SwitchBranch);
    cx.run_until_parked();
    let state = workspace.read_with(cx, |w, _| {
        assert!(w.branch_handle.is_open());
        w.branch_picker.as_ref().unwrap().0.clone()
    });
    state.update_in(cx, |state, window, cx| state.set_query("feat", window, cx));
    cx.run_until_parked();
    let value = state.read_with(cx, |state, _| state.highlighted().unwrap().value.clone());
    assert_eq!(value.as_ref(), "local:feature");
    state.update(cx, |_, cx| {
        cx.emit(crate::ui::command::CommandEvent::Confirm(value));
    });
    cx.run_until_parked();
    workspace.read_with(cx, |w, cx| {
        assert!(w.branch_picker.is_none());
        let snapshot = w.active_model().unwrap().read(cx).snapshot().unwrap();
        assert_eq!(
            super::BranchSummary::from_snapshot(snapshot).label.as_ref(),
            "feature"
        );
    });
}

#[test]
fn errors_split_into_a_title_and_details() {
    let (title, rest) = super::split_message("Push failed\nremote rejected");
    assert_eq!(title, "Push failed");
    assert_eq!(rest, "remote rejected");
    assert_eq!(
        super::success_title("Push main to origin").as_deref(),
        Some("Push main to origin")
    );
    assert_eq!(super::success_title("Stage a.rs"), None);
    assert_eq!(
        super::past_tense("Push main to origin"),
        "Pushed main to origin"
    );
    assert_eq!(super::past_tense("Pull with rebase"), "Pulled with rebase");
    assert_eq!(
        super::past_tense("Fetch all remotes"),
        "Fetched all remotes"
    );
    assert_eq!(super::past_tense("Pullover"), "Pullover");
}

#[test]
fn finished_toasts_say_what_happened_on_one_line() {
    let undo = "Undo with ⌘Z";
    assert_eq!(
        super::with_hint(
            &super::past_tense("Move 2 commits from feature onto main"),
            undo
        ),
        "Moved 2 commits from feature onto main · Undo with ⌘Z"
    );
    assert_eq!(
        super::with_hint(&super::past_tense("Sign 1 commit on main"), undo),
        "Signed 1 commit on main · Undo with ⌘Z"
    );
    assert_eq!(
        super::with_hint(&super::past_tense("Apply the changes of a6d6620"), undo),
        "Changes from a6d6620 are staged. Edit them, then commit."
    );
}

mod hosted {
    use std::sync::Arc;

    use bonsai_git::{Git, Head, Repository};
    use bonsai_keychain::{MemoryStore, Secret, TokenStore};
    use bonsai_providers::{
        Account, BoxFuture, HttpClient, ItemState, ProviderKind, Request, Response,
    };
    use gpui_kit::TestAppContext;

    use super::{Section, setup};
    use crate::{
        accounts::{Accounts, Connected, SignInMethod, accounts_path},
        commands,
        create_pull_sheet::Phase as CreatePhase,
        hosted::{HostedEnv, HostedView, Involves},
        inbox_view::InboxView,
        job_log::LineKind,
        session::Session,
    };

    mod check_runs;
    mod detail_rows;
    mod failed_reads;
    mod flows;
    mod forks_and_queues;
    mod hosts;
    mod list_keys;
    mod local_head;
    mod long_files;
    mod open_requests;
    mod open_screens;
    mod parity;
    mod polls;
    mod refusals;
    mod review_flow;
    mod threads;

    /// Answers each request with the first body whose key the URL contains.
    struct Canned(Vec<(&'static str, String)>);

    impl HttpClient for Canned {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
            let body = self
                .0
                .iter()
                .find(|(key, _)| request.url.contains(key))
                .map(|(_, body)| body.clone());
            Box::pin(async move {
                body.map(|body| Response {
                    status: 200,
                    headers: Vec::new(),
                    body: body.into_bytes(),
                })
                .ok_or_else(|| format!("unexpected request: {}", request.url))
            })
        }
    }

    fn git(dir: &std::path::Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=Ada Lovelace",
                "-c",
                "user.email=ada@example.com",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn pull(number: u64, head: &str, fork: &str, draft: bool) -> String {
        format!(
            r#"{{"number":{number},"title":"Pull {number}","body":"About **{head}**.","user":{{"login":"grace"}},"state":"open","draft":{draft},"merged_at":null,"head":{{"ref":"{head}","sha":"abc{number}","repo":{{"full_name":"{fork}"}}}},"base":{{"ref":"main","repo":{{"full_name":"ada/engine"}}}},"labels":[{{"name":"ui","color":"a2eeef"}}],"created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-12T09:00:00Z","html_url":"https://github.com/ada/engine/pull/{number}"}}"#
        )
    }

    #[gpui_kit::test]
    fn applies_a_reviewers_suggestion(cx: &mut TestAppContext) {
        use bonsai_providers::Method;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        std::fs::write(local.join("sync.rs"), "fn a() {}\nlet x = 1;\nlet y = 2;\n").unwrap();
        git(&local, &["add", "--all"]);
        git(&local, &["commit", "-q", "-m", "Start"]);
        git(&local, &["switch", "-q", "-c", "feature/sync"]);
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let client = Arc::new(Routes {
            routes: vec![
                (
                    Method::Get,
                    "/pulls?",
                    format!("[{}]", pull(7, "feature/sync", "ada/engine", false)),
                ),
                (Method::Get, "/issues/7/comments", "[]".into()),
            ],
            sent: std::sync::Mutex::new(Vec::new()),
        });
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client,
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        let change = |start, end, text: &str| crate::hosted::SuggestedChange {
            path: "sync.rs".into(),
            start,
            end,
            text: text.into(),
        };
        view.update(cx, |view, cx| {
            view.select(7, cx);
            view.apply_suggestion(change(2, 3, "let xy = (1, 2);"), cx);
        });
        cx.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(local.join("sync.rs")).unwrap(),
            "fn a() {}\nlet xy = (1, 2);\n"
        );

        // Lines that changed since the review are left alone.
        view.update(cx, |view, cx| {
            view.apply_suggestion(change(2, 2, "nope"), cx);
        });
        cx.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(local.join("sync.rs")).unwrap(),
            "fn a() {}\nlet xy = (1, 2);\n"
        );
    }

    #[gpui_kit::test]
    fn edits_and_deletes_own_line_comments(cx: &mut TestAppContext) {
        use bonsai_providers::Method;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let line = |id: u64, login: &str, body: &str| {
            format!(
                r#"{{"id":{id},"path":"sync.rs","line":2,"side":"RIGHT","user":{{"login":"{login}"}},"body":"{body}","created_at":"2026-11-12T09:00:00Z"}}"#
            )
        };
        let client = Arc::new(Routes {
            routes: vec![
                (
                    Method::Get,
                    "/pulls?",
                    format!("[{}]", pull(7, "feature/sync", "ada/engine", false)),
                ),
                (Method::Get, "/issues/7/comments", "[]".into()),
                (Method::Get, "/pulls/7/files", "[]".into()),
                (
                    Method::Get,
                    "/pulls/7/comments",
                    format!(
                        "[{},{}]",
                        line(31, "ada", "Rename this"),
                        line(32, "linus", "Agreed")
                    ),
                ),
                // Which threads are resolved: none.
                (Method::Post, "/graphql", r#"{"data":{}}"#.into()),
                (Method::Patch, "/pulls/comments/31", "{}".into()),
                (Method::Delete, "/pulls/comments/31", String::new()),
            ],
            sent: std::sync::Mutex::new(Vec::new()),
        });
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |view, cx| {
            view.select(7, cx);
            view.show_files(true, cx);
        });
        cx.run_until_parked();
        let lines = |cx: &mut gpui_kit::VisualTestContext| {
            view.read_with(cx, |view, _| {
                view.line_comments(7)
                    .iter()
                    .map(|c| (c.comment.body.clone(), view.can_edit_line_comment(c)))
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(
            lines(cx),
            [
                ("Rename this".to_owned(), true),
                ("Agreed".to_owned(), false)
            ]
        );
        view.update_in(cx, |view, window, cx| view.edit_comment("31", window, cx));
        let editor = view.read_with(cx, |view, _| view.comment_edit().unwrap().1.clone());
        editor.update_in(cx, |e, window, cx| {
            e.set_value("Rename it to sync", window, cx);
        });
        view.update(cx, crate::hosted::HostedView::save_comment_edit);
        cx.run_until_parked();
        assert_eq!(lines(cx)[0].0, "Rename it to sync");
        let sent = client.sent.lock().unwrap().clone();
        assert!(
            sent.iter()
                .any(|(url, body)| url.ends_with("/pulls/comments/31")
                    && body["body"] == "Rename it to sync")
        );
        view.update(cx, |view, cx| view.confirm_delete_comment(Some("31"), cx));
        view.update(cx, crate::hosted::HostedView::delete_comment);
        cx.run_until_parked();
        assert_eq!(lines(cx), [("Agreed".to_owned(), false)]);
    }

    #[gpui_kit::test]
    fn checks_pull_requests_out_in_worktrees(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let upstream = root.join("upstream");
        Repository::init(&Git::locate(None).unwrap(), &upstream, Some("main")).unwrap();
        git(&upstream, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(&upstream, &["switch", "-q", "-c", "feature/sync"]);
        git(&upstream, &["commit", "-q", "--allow-empty", "-m", "Sync"]);
        git(&upstream, &["switch", "-q", "main"]);
        git(
            &upstream,
            &["commit", "-q", "--allow-empty", "-m", "From a fork"],
        );
        let fork = git(&upstream, &["rev-parse", "HEAD"]);
        git(&upstream, &["update-ref", "refs/pull/6/head", &fork]);
        git(&upstream, &["reset", "-q", "--hard", "HEAD~1"]);

        let local = root.join("engine");
        git(
            &root,
            &["clone", "-q", upstream.to_str().unwrap(), "engine"],
        );
        let hosted = "https://github.com/ada/engine.git";
        git(&local, &["remote", "set-url", "origin", hosted]);
        git(
            &local,
            &[
                "config",
                &format!("url.{}.insteadOf", upstream.display()),
                hosted,
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let client = Canned(vec![(
            "/repos/ada/engine/pulls",
            format!(
                "[{},{}]",
                pull(7, "feature/sync", "ada/engine", false),
                pull(6, "layout", "grace/engine", true)
            ),
        )]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: Arc::new(client),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        let active_root = |cx: &mut gpui_kit::VisualTestContext| {
            workspace.read_with(cx, |w, cx| {
                w.tabs[w.active]
                    .model
                    .read(cx)
                    .repository()
                    .root()
                    .to_path_buf()
            })
        };

        // A branch from the same repository: a tracking branch in a folder
        // next to this one, opened in a tab. The current branch stays.
        view.update(cx, HostedView::check_out_in_worktree);
        cx.run_until_parked();
        let sync = root.join("engine-feature-sync");
        assert_eq!(active_root(cx), sync);
        assert_eq!(git(&sync, &["branch", "--show-current"]), "feature/sync");
        assert_eq!(
            git(&sync, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
            "origin/feature/sync"
        );
        assert_eq!(git(&local, &["branch", "--show-current"]), "main");

        // A fork's, by its pull ref, into pr-6.
        workspace.update(cx, |w, cx| w.open_path(&local, true, cx).unwrap());
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |view, cx| {
            view.select(6, cx);
            view.check_out_in_worktree(cx);
        });
        cx.run_until_parked();
        let pr = root.join("engine-pr-6");
        assert_eq!(active_root(cx), pr);
        assert_eq!(git(&pr, &["rev-parse", "HEAD"]), fork);
    }

    #[gpui_kit::test]
    fn lists_pull_requests_and_checks_them_out(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        // The hosted repository, with a branch and a fork's pull ref.
        let upstream = root.join("upstream");
        Repository::init(&Git::locate(None).unwrap(), &upstream, Some("main")).unwrap();
        git(&upstream, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(&upstream, &["switch", "-q", "-c", "feature/sync"]);
        git(&upstream, &["commit", "-q", "--allow-empty", "-m", "Sync"]);
        git(&upstream, &["switch", "-q", "main"]);
        git(
            &upstream,
            &["commit", "-q", "--allow-empty", "-m", "From a fork"],
        );
        let fork = git(&upstream, &["rev-parse", "HEAD"]);
        git(&upstream, &["update-ref", "refs/pull/6/head", &fork]);
        git(&upstream, &["reset", "-q", "--hard", "HEAD~1"]);

        let local = root.join("engine");
        git(
            &root,
            &["clone", "-q", upstream.to_str().unwrap(), "engine"],
        );
        let hosted = "https://github.com/ada/engine.git";
        git(&local, &["remote", "set-url", "origin", hosted]);
        git(
            &local,
            &[
                "config",
                &format!("url.{}.insteadOf", upstream.display()),
                hosted,
            ],
        );

        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        let mut accounts = Accounts::load(accounts_path(&root), store.clone());
        accounts
            .add(
                Connected {
                    account: Account {
                        kind: ProviderKind::GitHub,
                        host: "github.com".into(),
                        api_url: "https://api.github.com".into(),
                        username: "ada".into(),
                        display_name: None,
                        avatar_url: None,
                    },
                    method: SignInMethod::Token,
                },
                &Secret::new("t"),
            )
            .unwrap();
        let client = Canned(vec![
            (
                "/repos/ada/engine/pulls",
                format!(
                    "[{},{}]",
                    pull(7, "feature/sync", "ada/engine", false),
                    pull(6, "layout", "grace/engine", true)
                ),
            ),
            (
                "/repos/ada/engine/issues",
                r#"[{"number":9,"title":"Crash on empty repo","body":"","user":{"login":"margaret"},"state":"open","labels":[],"comments":3,"created_at":"2026-11-01T09:00:00Z","updated_at":"2026-11-02T09:00:00Z","html_url":"https://github.com/ada/engine/issues/9"}]"#.to_owned(),
            ),
        ]);

        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: Arc::new(client),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.read_with(cx, |view, _| {
            assert_eq!(view.error(), None);
            let numbers: Vec<u64> = view.items().iter().map(|i| i.number).collect();
            assert_eq!(numbers, [7, 6]);
            assert_eq!(view.items()[1].state, ItemState::Draft);
            assert_eq!(view.selected().map(|i| i.number), Some(7));
        });

        // A pull request from the same repository: its own tracking branch.
        view.update(cx, HostedView::check_out);
        cx.run_until_parked();
        let head = || {
            let repository = Repository::open(&Git::locate(None).unwrap(), &local).unwrap();
            match repository.snapshot().unwrap().head {
                Head::Branch { name, .. } => name,
                Head::Detached { .. } => "detached".into(),
            }
        };
        assert_eq!(head(), "feature/sync");
        assert_eq!(
            git(
                &local,
                &["rev-parse", "--abbrev-ref", "feature/sync@{upstream}"]
            ),
            "origin/feature/sync"
        );

        // One from a fork: fetched by its pull ref into pr-6.
        view.update(cx, |view, cx| view.select(6, cx));
        view.update(cx, HostedView::check_out);
        cx.run_until_parked();
        assert_eq!(head(), "pr-6");
        assert_eq!(git(&local, &["rev-parse", "HEAD"]), fork);

        cx.dispatch_action(commands::ShowIssues);
        cx.run_until_parked();
        let issues = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        issues.read_with(cx, |view, _| {
            assert_eq!(view.items().len(), 1);
            assert_eq!(view.items()[0].comments, Some(3));
            assert!(view.items()[0].pull.is_none());
        });

        // Work on the issue starts on a branch from the default branch,
        // described as closing it.
        issues.update(cx, HostedView::start_branch);
        cx.run_until_parked();
        assert_eq!(head(), "9-crash-on-empty-repo");
        assert_eq!(
            git(&local, &["rev-parse", "HEAD"]),
            git(&local, &["rev-parse", "origin/main"])
        );
        assert_eq!(
            git(
                &local,
                &["config", "branch.9-crash-on-empty-repo.description"]
            ),
            "Crash on empty repo\n\nCloses #9"
        );
    }

    #[gpui_kit::test]
    fn deletes_a_merged_pull_requests_branch(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let upstream = root.join("upstream");
        Repository::init(&Git::locate(None).unwrap(), &upstream, Some("main")).unwrap();
        git(&upstream, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        for branch in ["feature/done", "feature/wip"] {
            git(&upstream, &["branch", branch]);
        }
        let local = root.join("engine");
        git(
            &root,
            &["clone", "-q", upstream.to_str().unwrap(), "engine"],
        );
        let hosted = "https://github.com/ada/engine.git";
        git(&local, &["remote", "set-url", "origin", hosted]);
        git(
            &local,
            &[
                "config",
                &format!("url.{}.insteadOf", upstream.display()),
                hosted,
            ],
        );
        // One local branch matches the remote's; the other has a commit
        // that was never pushed.
        git(
            &local,
            &["branch", "--track", "feature/done", "origin/feature/done"],
        );
        git(&local, &["switch", "-q", "--track", "origin/feature/wip"]);
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Unpushed"]);
        git(&local, &["switch", "-q", "main"]);

        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        let mut accounts = Accounts::load(accounts_path(&root), store.clone());
        accounts
            .add(
                Connected {
                    account: Account {
                        kind: ProviderKind::GitHub,
                        host: "github.com".into(),
                        api_url: "https://api.github.com".into(),
                        username: "ada".into(),
                        display_name: None,
                        avatar_url: None,
                    },
                    method: SignInMethod::Token,
                },
                &Secret::new("t"),
            )
            .unwrap();
        let merged = |number: u64, head: &str| {
            pull(number, head, "ada/engine", false)
                .replace(r#""state":"open""#, r#""state":"closed""#)
                .replace(
                    r#""merged_at":null"#,
                    r#""merged_at":"2026-11-12T09:00:00Z""#,
                )
        };
        let client = Canned(vec![(
            "/repos/ada/engine/pulls",
            format!(
                "[{},{},{}]",
                merged(7, "feature/done"),
                merged(5, "feature/wip"),
                pull(4, "main", "ada/engine", false)
            ),
        )]);

        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: Arc::new(client),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        let leftover = |number: u64, cx: &mut gpui_kit::VisualTestContext| {
            view.update(cx, |view, cx| {
                view.select(number, cx);
                let item = view.selected().cloned().unwrap();
                view.leftover_branch(&item, cx)
            })
        };
        // An open pull request has nothing to clean up.
        assert_eq!(leftover(4, cx), None);
        let wip = leftover(5, cx).unwrap();
        assert_eq!(wip.branch, "feature/wip");
        assert!(!wip.local, "keeps a local branch with unpushed commits");
        let done = leftover(7, cx).unwrap();
        assert_eq!(done.remote, "origin");
        assert!(done.local);

        view.update(cx, HostedView::delete_merged_branch);
        cx.run_until_parked();
        let branches = |dir: &std::path::Path| git(dir, &["branch", "--format=%(refname:short)"]);
        assert!(!branches(&upstream).contains("feature/done"));
        assert!(!branches(&local).contains("feature/done"));
        assert!(branches(&local).contains("feature/wip"));
        assert_eq!(leftover(7, cx), None);
    }

    #[gpui_kit::test]
    fn the_commit_box_offers_open_issues_to_close(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let client = Canned(vec![(
            "/repos/ada/engine/issues",
            r#"[{"number":9,"title":"Crash on empty repo","body":"","user":{"login":"margaret"},"state":"open","labels":[],"comments":0,"created_at":"2026-11-01T09:00:00Z","updated_at":"2026-11-02T09:00:00Z","html_url":"https://github.com/ada/engine/issues/9"}]"#.to_owned(),
        )]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: Arc::new(client),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        let changes = workspace.read_with(cx, |w, _| w.tabs[w.active].changes.clone());
        let composer = changes
            .read_with(cx, |changes, _| changes.composer().cloned())
            .expect("the commit box is shown");
        composer.read_with(cx, |composer, _| {
            assert_eq!(composer.issues(), [(9, "Crash on empty repo".to_owned())]);
        });
        composer.update_in(cx, |composer, window, cx| {
            composer.close_issue("Fixes #9", window, cx);
        });
        composer.read_with(cx, |composer, cx| {
            assert_eq!(composer.message(cx), "\n\nFixes #9");
        });
    }

    #[gpui_kit::test]
    fn offers_the_trailers_the_history_uses(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["config", "user.name", "Ada"]);
        git(&local, &["config", "user.email", "ada@example.com"]);
        for message in [
            "Start\n\nReviewed-by: Grace <grace@example.com>",
            "Speed up\n\nReviewed-by: Alan <alan@example.com>\nFixes: #4",
            "Tidy\n\nSigned-off-by: Ada <ada@example.com>",
        ] {
            git(&local, &["commit", "-q", "--allow-empty", "-m", message]);
        }
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        let changes = workspace.read_with(cx, |w, _| w.tabs[w.active].changes.clone());
        let composer = changes
            .read_with(cx, |changes, _| changes.composer().cloned())
            .expect("the commit box is shown");
        composer.read_with(cx, |composer, _| {
            let keys: Vec<&str> = composer.trailers().iter().map(|t| t.key.as_str()).collect();
            assert_eq!(keys, ["Reviewed-by", "Fixes"]);
            assert_eq!(
                composer.trailers()[0].values,
                ["Alan <alan@example.com>", "Grace <grace@example.com>"]
            );
        });
        composer.update_in(cx, |composer, window, cx| {
            composer.add_trailer_line("Reviewed-by: Grace <grace@example.com>", false, window, cx);
            composer.add_trailer_line("Fixes: ", true, window, cx);
        });
        composer.update_in(cx, |composer, window, cx| {
            // Twice is still one line.
            composer.add_trailer_line("Fixes: ", true, window, cx);
        });
        composer.read_with(cx, |composer, cx| {
            let body = composer.body_text(cx);
            assert_eq!(body, "Reviewed-by: Grace <grace@example.com>\nFixes: ");
            assert_eq!(composer.body_cursor(cx), body.len());
            // A trailer left without a value isn't committed.
            assert_eq!(
                composer.message(cx),
                "\n\nReviewed-by: Grace <grace@example.com>"
            );
        });
        // A line someone typed that only looks like one stays.
        composer.update_in(cx, |composer, window, cx| {
            composer.set_message("Plan\n\nLeft to do\nTODO:", window, cx);
        });
        composer.read_with(cx, |composer, cx| {
            assert_eq!(composer.message(cx), "Plan\n\nLeft to do\nTODO:");
        });
    }

    #[gpui_kit::test]
    fn absorbs_staged_fixes_into_the_commits_they_fix(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        // Absorb's rebase commits, so it needs an identity even where Git
        // has no global one, as on CI.
        git(&local, &["config", "user.name", "Ada"]);
        git(&local, &["config", "user.email", "ada@example.com"]);
        std::fs::write(local.join("a.txt"), "a1\na2\na3\n").unwrap();
        git(&local, &["add", "."]);
        git(&local, &["commit", "-q", "-m", "Add a"]);
        std::fs::write(local.join("a.txt"), "a1\nA2\na3\n").unwrap();
        git(&local, &["commit", "-q", "-am", "Shout a2"]);
        std::fs::write(local.join("a.txt"), "a1\nA2!\na3\n").unwrap();
        git(&local, &["add", "."]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        let changes = workspace.read_with(cx, |w, _| w.tabs[w.active].changes.clone());
        let composer = changes
            .read_with(cx, |changes, _| changes.composer().cloned())
            .expect("the commit box is shown");
        cx.dispatch_action(commands::AbsorbStaged);
        cx.run_until_parked();
        composer.read_with(cx, |composer, _| {
            let Some(Ok(plan)) = composer.absorb_plan() else {
                panic!("a plan");
            };
            assert_eq!(plan.targets.len(), 1);
            assert_eq!(plan.targets[0].summary, "Shout a2");
        });
        composer.update(cx, crate::composer::CommitComposer::absorb_now);
        cx.run_until_parked();
        assert!(composer.read_with(cx, |composer, _| composer.absorb_plan().is_none()));
        let log = std::process::Command::new("git")
            .args(["log", "--format=%s"])
            .current_dir(&local)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&log.stdout), "Shout a2\nAdd a\n");
        let shown = std::process::Command::new("git")
            .args(["show", "HEAD:a.txt"])
            .current_dir(&local)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&shown.stdout), "a1\nA2!\na3\n");
    }

    #[gpui_kit::test]
    fn filters_pull_requests_to_mine_and_to_review(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let mine =
            pull(3, "mine", "ada/engine", false).replace(r#""login":"grace""#, r#""login":"Ada""#);
        let review = pull(2, "review", "ada/engine", false).replace(
            r#""labels":"#,
            r#""requested_reviewers":[{"login":"ada"}],"labels":"#,
        );
        let other = pull(1, "other", "ada/engine", false);
        let client = Canned(vec![(
            "/repos/ada/engine/pulls",
            format!("[{mine},{review},{other}]"),
        )]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: Arc::new(client),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        let shown = |cx: &mut gpui_kit::VisualTestContext| {
            view.read_with(cx, |view, _| {
                view.shown().iter().map(|i| i.number).collect::<Vec<_>>()
            })
        };
        assert_eq!(shown(cx), [3, 2, 1]);
        view.update(cx, |view, cx| view.set_involves(Involves::Mine, cx));
        assert_eq!(shown(cx), [3]);
        view.update(cx, |view, cx| {
            view.set_involves(Involves::ReviewRequested, cx);
        });
        assert_eq!(shown(cx), [2]);
        view.update(cx, |view, cx| {
            view.set_involves(Involves::Everyone, cx);
            view.set_query("other", cx);
        });
        assert_eq!(shown(cx), [1]);
        view.update(cx, |view, cx| view.set_query("", cx));
        assert_eq!(shown(cx), [3, 2, 1]);
    }

    #[gpui_kit::test]
    fn searches_the_host_from_the_filter(cx: &mut TestAppContext) {
        use crate::hosted::SearchStatus;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let loaded = pull(2, "crash-guard", "ada/engine", false).replace("Pull 2", "Crash guard");
        // The search finds #2 again, which is loaded, and #12, an old
        // merged pull request that isn't, matched in its description.
        let found = r#"{"total_count":2,"incomplete_results":false,"items":[
 {"repository_url":"https://api.github.com/repos/ada/engine","html_url":"https://github.com/ada/engine/pull/2","number":2,
  "title":"Crash guard","user":{"login":"grace"},"labels":[],"state":"open","comments":0,"created_at":"2026-11-10T09:00:00Z",
  "updated_at":"2026-11-12T09:00:00Z","pull_request":{"merged_at":null},"body":""},
 {"repository_url":"https://api.github.com/repos/ada/engine","html_url":"https://github.com/ada/engine/pull/12","number":12,
  "title":"Guard start-up","user":{"login":"grace"},"labels":[],"state":"closed","comments":3,"created_at":"2023-02-01T09:00:00Z",
  "updated_at":"2023-02-03T09:00:00Z","pull_request":{"merged_at":"2023-02-03T09:00:00Z"},"body":"Fixes the crash on start."}
]}"#;
        let full = pull(12, "fix/crash", "ada/engine", false)
            .replace(r#""state":"open""#, r#""state":"closed""#)
            .replace(
                r#""merged_at":null"#,
                r#""merged_at":"2023-02-03T09:00:00Z""#,
            )
            .replace("Pull 12", "Guard start-up");
        let client = Canned(vec![
            ("/search/issues", found.to_owned()),
            ("/repos/ada/engine/pulls/12", full),
            (
                "/repos/ada/engine/pulls?",
                format!("[{},{loaded}]", pull(3, "docs", "ada/engine", false)),
            ),
        ]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: Arc::new(client),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |view, cx| {
            view.set_filter(bonsai_providers::StateFilter::All, cx);
        });
        cx.run_until_parked();
        let shown = |cx: &mut gpui_kit::VisualTestContext| {
            view.read_with(cx, |view, _| {
                view.shown().iter().map(|i| i.number).collect::<Vec<_>>()
            })
        };
        let status = |cx: &mut gpui_kit::VisualTestContext| {
            view.read_with(cx, |view, _| view.search_status().clone())
        };
        assert_eq!(shown(cx), [3, 2]);

        // The loaded match shows at once; the host is asked once typing
        // pauses.
        view.update(cx, |view, cx| view.set_query("crash", cx));
        assert_eq!(shown(cx), [2]);
        assert_eq!(status(cx), SearchStatus::Searching);
        cx.run_until_parked();
        assert_eq!(status(cx), SearchStatus::Searching);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(400));
        cx.run_until_parked();
        assert_eq!(shown(cx), [2, 12]);
        assert_eq!(status(cx), SearchStatus::Found(1));
        view.read_with(cx, |view, _| {
            assert!(view.found_on_host(12) && !view.found_on_host(2));
            assert_eq!(view.items().iter().filter(|i| i.number == 2).count(), 1);
            let old = view.items().iter().find(|i| i.number == 12).unwrap();
            assert_eq!(old.state, ItemState::Merged);
            assert_eq!(old.pull.as_ref().unwrap().head, "");
        });

        // Opening it reads its branches.
        view.update(cx, |view, cx| {
            view.select(12, cx);
            view.load_conversation(cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            let pull = view.selected().unwrap().pull.clone().unwrap();
            assert_eq!(
                (pull.head.as_str(), pull.base.as_str()),
                ("fix/crash", "main")
            );
        });

        // Clearing the filter drops what the search found, but the one
        // shown stays.
        view.update(cx, |view, cx| view.set_query("", cx));
        assert_eq!(shown(cx), [3, 2, 12]);
        assert_eq!(status(cx), SearchStatus::Idle);
        view.update(cx, |view, cx| {
            view.select(3, cx);
            view.set_query("docs", cx);
        });
        assert_eq!(shown(cx), [3]);
        view.update(cx, |view, cx| view.set_query("", cx));
        assert_eq!(shown(cx), [3, 2]);
    }

    #[gpui_kit::test]
    fn asks_someone_to_review_a_pull_request(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        // Linus owns the changed file, so he is offered first.
        std::fs::write(local.join("CODEOWNERS"), "src/ @linus @org/sync\n").unwrap();
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let pull = pull(1, "feature", "ada/engine", false);
        let client = Canned(vec![
            (
                "/assignees",
                r#"[{"login":"grace"},{"login":"ada"},{"login":"linus"}]"#.to_owned(),
            ),
            ("/requested_reviewers", "{}".to_owned()),
            (
                "/pulls/1/files",
                r#"[{"filename":"src/sync.rs","status":"modified","additions":1,"deletions":0,"patch":"@@ -1 +1,2 @@\n a\n+b"}]"#
                    .to_owned(),
            ),
            ("/repos/ada/engine/pulls?", format!("[{pull}]")),
        ]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: Arc::new(client),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |view, cx| view.select(1, cx));
        cx.run_until_parked();
        // Who can review is read as the menu opens.
        assert_eq!(
            view.read_with(cx, |view, _| view.candidates().cloned()),
            None
        );
        view.update(cx, HostedView::load_reviewer_choices);
        cx.run_until_parked();
        let choices = |cx: &mut gpui_kit::VisualTestContext| {
            view.read_with(cx, |view, _| {
                let item = view.selected().unwrap();
                view.reviewer_choices(item)
                    .into_iter()
                    .map(|p| p.username)
                    .collect::<Vec<_>>()
            })
        };
        // Grace opened it, so she can't review it.
        assert!(view.read_with(cx, |view, _| view.can_request_reviewers()));
        assert_eq!(choices(cx), ["linus", "ada"]);
        // The comment box offers people after `@` and items after `#`.
        view.read_with(cx, |view, _| {
            let values = |trigger, query| {
                view.suggestions(trigger, query)
                    .into_iter()
                    .map(|s| s.value.to_string())
                    .collect::<Vec<_>>()
            };
            assert_eq!(values('@', ""), ["@grace", "@ada", "@linus"]);
            assert_eq!(values('@', "LI"), ["@linus"]);
            assert_eq!(values('#', ""), ["#1"]);
            assert_eq!(values('#', "nothing"), Vec::<String>::new());
        });
        assert_eq!(
            view.read_with(cx, |view, _| view.owners_of(view.selected().unwrap())),
            ["linus"]
        );
        view.update(cx, |view, cx| view.request_review(&"linus".into(), cx));
        cx.run_until_parked();
        let asked = view.read_with(cx, |view, _| {
            view.selected()
                .unwrap()
                .pull
                .as_ref()
                .unwrap()
                .reviewers
                .clone()
        });
        assert_eq!(asked, [bonsai_providers::Reviewer::from("linus")]);
        assert_eq!(choices(cx), ["ada"]);
    }

    /// Answers a pull request's reviewers on GitHub and keeps what was
    /// sent: who is asked, who reviewed how, and the repository's teams.
    struct ReviewersHost {
        pull: String,
        sent: std::sync::Mutex<Vec<(bonsai_providers::Method, String, String)>>,
        /// Whether Linus is still asked.
        linus_asked: std::sync::atomic::AtomicBool,
    }

    impl HttpClient for ReviewersHost {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
            use bonsai_providers::Method;
            use std::sync::atomic::Ordering;
            let url = request.url.clone();
            // Merge readiness is read over GraphQL: not about reviewers.
            if request.method != Method::Get && !url.ends_with("/graphql") {
                self.sent.lock().unwrap().push((
                    request.method,
                    url.clone(),
                    String::from_utf8_lossy(&request.body).into_owned(),
                ));
            }
            let body = match request.method {
                Method::Get if url.contains("/requested_reviewers") => {
                    let linus = if self.linus_asked.load(Ordering::SeqCst) {
                        r#"{"login":"linus"}"#
                    } else {
                        ""
                    };
                    format!(r#"{{"users":[{linus}],"teams":[{{"name":"Core","slug":"core"}}]}}"#)
                }
                Method::Get if url.contains("/pulls/1/reviews") => {
                    r#"[{"id":82,"user":{"login":"margaret"},"state":"APPROVED"},
                        {"id":83,"user":{"login":"grace"},"state":"COMMENTED"}]"#
                        .to_owned()
                }
                Method::Get if url.contains("/teams") => {
                    r#"[{"name":"Core","slug":"core"},{"name":"Docs","slug":"docs"}]"#.to_owned()
                }
                Method::Get if url.contains("/assignees") => {
                    r#"[{"login":"linus"},{"login":"margaret"}]"#.to_owned()
                }
                Method::Get if url.contains("/repos/ada/engine/pulls?") => {
                    format!("[{}]", self.pull)
                }
                Method::Get => "[]".to_owned(),
                Method::Delete if url.ends_with("/requested_reviewers") => {
                    self.linus_asked.store(false, Ordering::SeqCst);
                    "{}".to_owned()
                }
                _ => "{}".to_owned(),
            };
            Box::pin(async move {
                Ok(Response {
                    status: 200,
                    headers: Vec::new(),
                    body: body.into_bytes(),
                })
            })
        }
    }

    #[gpui_kit::test]
    fn manages_a_pull_requests_reviewers(cx: &mut TestAppContext) {
        use bonsai_providers::{Method, ReviewState, Reviewer};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let mut pull = pull(1, "feature", "ada/engine", false);
        pull.insert_str(
            pull.len() - 1,
            r#","requested_reviewers":[{"login":"linus"}],"requested_teams":[{"name":"Core","slug":"core"}]"#,
        );
        let host = Arc::new(ReviewersHost {
            pull,
            sent: std::sync::Mutex::new(Vec::new()),
            linus_asked: std::sync::atomic::AtomicBool::new(true),
        });
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: host.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |view, cx| view.select(1, cx));
        cx.run_until_parked();
        let shown = |cx: &mut gpui_kit::VisualTestContext| {
            view.read_with(cx, |view, _| {
                view.shown_reviewers(view.selected().unwrap())
                    .into_iter()
                    .map(|s| (s.reviewer.name().to_owned(), s.state))
                    .collect::<Vec<_>>()
            })
        };
        // Grace opened it: her own comment isn't a review.
        assert_eq!(
            shown(cx),
            [
                ("margaret".to_owned(), ReviewState::Approved),
                ("linus".to_owned(), ReviewState::Requested),
                ("Core".to_owned(), ReviewState::Requested),
            ]
        );
        // Core is asked already, so only Docs is offered, once the menu
        // opens.
        assert!(view.read_with(cx, |view, _| view.teams().is_none()));
        view.update(cx, HostedView::load_reviewer_choices);
        cx.run_until_parked();
        let teams = view.read_with(cx, |view, _| view.team_choices(view.selected().unwrap()));
        assert_eq!(
            teams,
            [Reviewer::Team {
                slug: "docs".into(),
                name: "Docs".into()
            }]
        );
        view.update(cx, |view, cx| view.request_review(&teams[0], cx));
        cx.run_until_parked();
        view.update(cx, |view, cx| view.remove_reviewer(&"linus".into(), cx));
        cx.run_until_parked();
        assert_eq!(
            shown(cx),
            [
                ("margaret".to_owned(), ReviewState::Approved),
                ("Core".to_owned(), ReviewState::Requested),
            ]
        );
        view.update(cx, |view, cx| view.rerequest_review(&"margaret".into(), cx));
        cx.run_until_parked();
        // Dismissing needs a message.
        view.update_in(cx, |view, window, cx| {
            view.start_dismiss("82", "margaret", window, cx);
            view.send_dismiss(cx);
        });
        cx.run_until_parked();
        let message = view.read_with(cx, |view, _| view.dismissing().unwrap().message.clone());
        message.update_in(cx, |input, window, cx| {
            input.set_value("Outdated by the rewrite", window, cx);
        });
        view.update(cx, crate::hosted::HostedView::send_dismiss);
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.dismissing().is_none()));
        let pulls = "https://api.github.com/repos/ada/engine/pulls/1";
        assert_eq!(
            host.sent.lock().unwrap().clone(),
            [
                (
                    Method::Post,
                    format!("{pulls}/requested_reviewers"),
                    r#"{"reviewers":[],"team_reviewers":["docs"]}"#.to_owned()
                ),
                (
                    Method::Delete,
                    format!("{pulls}/requested_reviewers"),
                    r#"{"reviewers":["linus"]}"#.to_owned()
                ),
                (
                    Method::Post,
                    format!("{pulls}/requested_reviewers/rerequest"),
                    r#"{"reviewers":["margaret"]}"#.to_owned()
                ),
                (
                    Method::Put,
                    format!("{pulls}/reviews/82/dismissals"),
                    r#"{"message":"Outdated by the rewrite","event":"DISMISS"}"#.to_owned()
                ),
            ]
        );
    }

    #[gpui_kit::test]
    fn marks_a_draft_ready_and_back(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let draft = pull(6, "layout", "ada/engine", true);
        // Both GraphQL calls get this answer: the pull request's id, then
        // the mutation's result.
        let client = Canned(vec![
            (
                "/graphql",
                r#"{"data":{"repository":{"pullRequest":{"id":"PR_6"}},"done":{}}}"#.to_owned(),
            ),
            ("/repos/ada/engine/pulls?", format!("[{draft}]")),
        ]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: Arc::new(client),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |view, cx| view.select(6, cx));
        let state = |cx: &mut gpui_kit::VisualTestContext| {
            view.read_with(cx, |view, _| view.selected().unwrap().state)
        };
        assert_eq!(state(cx), ItemState::Draft);
        assert!(view.read_with(cx, |view, _| view.can_set_draft()));
        view.update(cx, |view, cx| view.set_draft(false, cx));
        cx.run_until_parked();
        assert_eq!(state(cx), ItemState::Open);
        view.update(cx, |view, cx| view.set_draft(true, cx));
        cx.run_until_parked();
        assert_eq!(state(cx), ItemState::Draft);
    }

    #[gpui_kit::test]
    fn shows_ci_runs_and_reruns_a_failed_one(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        // CI runs on pushes only, so it can't be started by hand.
        std::fs::create_dir_all(local.join(".github/workflows")).unwrap();
        std::fs::write(local.join(".github/workflows/ci.yml"), "on: push\n").unwrap();
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let runs = r#"{"workflow_runs":[
  {"id":10,"name":"CI","display_title":"Fix the build","head_branch":"main","head_sha":"def456",
   "event":"push","status":"completed","conclusion":"failure","created_at":"2026-12-01T09:00:00Z",
   "html_url":"https://github.com/ada/engine/actions/runs/10","actor":{"login":"grace"}},
  {"id":9,"name":"Release","display_title":"Release 1.0","head_branch":"main","head_sha":"abc123",
   "event":"workflow_dispatch","status":"completed","conclusion":"success","created_at":"2026-11-30T09:00:00Z",
   "html_url":"https://github.com/ada/engine/actions/runs/9","actor":null}
]}"#;
        std::fs::create_dir_all(local.join("src")).unwrap();
        std::fs::write(
            local.join("src/lib.rs"),
            "fn a() {}\nfn b() -> u64 { -1 }\n",
        )
        .unwrap();
        let client = Canned(vec![
            ("/actions/runs/10/rerun-failed-jobs", "{}".to_owned()),
            (
                "/actions/runs/10/artifacts",
                r#"{"total_count":2,"artifacts":[
  {"id":31,"name":"test-results","size_in_bytes":2048,"expired":false,"expires_at":"2027-03-01T09:00:00Z"},
  {"id":30,"name":"coverage","size_in_bytes":4096,"expired":true,"expires_at":"2026-11-01T09:00:00Z"}]}"#
                    .to_owned(),
            ),
            (
                "/actions/runs/9/artifacts",
                r#"{"total_count":0,"artifacts":[]}"#.to_owned(),
            ),
            (
                "/check-runs/22/annotations",
                r#"[{"path":"src/lib.rs","start_line":2,"end_line":2,"annotation_level":"failure",
   "title":"","message":"cannot apply unary operator `-` to type `u64`"},
  {"path":".github","start_line":1,"end_line":1,"annotation_level":"failure",
   "title":"","message":"Process completed with exit code 101."}]"#
                    .to_owned(),
            ),
            (
                "/actions/jobs/22/logs",
                "2026-12-01T09:00:01.0000000Z ##[group]Run cargo test\n2026-12-01T09:00:02.0000000Z ##[endgroup]\n2026-12-01T09:00:03.0000000Z \u{1b}[31merror\u{1b}[0m: 1 test failed\n".to_owned(),
            ),
            (
                "/actions/runs/10/jobs",
                r#"{"jobs":[{"id":21,"name":"core","status":"completed","conclusion":"success","html_url":null},
  {"id":22,"name":"macos","status":"completed","conclusion":"failure","html_url":null}]}"#
                    .to_owned(),
            ),
            (
                "/actions/runs/9/jobs",
                r#"{"jobs":[{"name":"publish","status":"completed","conclusion":"success","html_url":null}]}"#
                    .to_owned(),
            ),
            ("/actions/runs?per_page=30", runs.to_owned()),
            (
                "/actions/workflows?per_page=100",
                r#"{"workflows":[{"id":11,"name":"CI","path":".github/workflows/ci.yml","state":"active"},
  {"id":13,"name":"Release","path":".github/workflows/release.yml","state":"active"}]}"#
                    .to_owned(),
            ),
            ("/actions/workflows/13/dispatches", String::new()),
        ]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: Arc::new(client),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowRuns);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.runs_view()).unwrap();
        view.read_with(cx, |view, cx| {
            assert_eq!(view.runs().len(), 2);
            assert_eq!(view.selected().unwrap().title, "Fix the build");
            let jobs: Vec<_> = view
                .jobs()
                .unwrap()
                .iter()
                .map(|j| j.name.as_str())
                .collect();
            assert_eq!(jobs, ["core", "macos"]);
            // The failed job's log opens on its own, cleaned up, at its
            // first error.
            let (job, log) = view.open_log().unwrap();
            assert_eq!(job, "22");
            let viewer = log.unwrap().read(cx);
            let log = viewer.log();
            let lines: Vec<(&str, LineKind)> =
                (0..log.len()).map(|i| (log.line(i), log.kind(i))).collect();
            assert_eq!(
                lines,
                [
                    ("Run cargo test", LineKind::Group),
                    ("error: 1 test failed", LineKind::Error)
                ]
            );
            assert_eq!(viewer.target(), Some(1));
            assert_eq!(viewer.error_position(), (Some(0), 1));
        });
        // Find searches the whole log and counts its matches.
        let viewer = view.read_with(cx, |view, _| view.open_log().unwrap().1.unwrap().clone());
        assert!(view.update_in(cx, crate::runs_view::RunsView::find_in_log));
        viewer.update(cx, |viewer, cx| viewer.search("test".into(), cx));
        cx.run_until_parked();
        viewer.read_with(cx, |viewer, _| {
            // From the error it was at.
            assert_eq!(viewer.match_position(), Some((Some(1), 2)));
        });
        viewer.update(cx, |viewer, cx| viewer.go_to_match(true, cx));
        viewer.read_with(cx, |viewer, _| {
            assert_eq!(viewer.match_position(), Some((Some(0), 2)));
            assert_eq!(viewer.target(), Some(0));
        });
        view.read_with(cx, |view, _| {
            let artifacts: Vec<_> = view
                .artifacts()
                .unwrap()
                .iter()
                .map(|a| (a.name.as_str(), a.expired))
                .collect();
            assert_eq!(artifacts, [("test-results", false), ("coverage", true)]);
            let notes: Vec<_> = view
                .annotations()
                .iter()
                .map(|a| (a.job.as_str(), a.path.as_str(), a.start_line))
                .collect();
            assert_eq!(notes, [("22", "src/lib.rs", 2), ("22", ".github", 1)]);
        });
        // An annotation on a folder, not a file, is copied.
        view.update(cx, |view, cx| view.open_annotation(".github", 1, cx));
        assert_eq!(
            view.read_with(cx, |view, _| view.notice().map(str::to_owned)),
            Some(".github isn't in the work tree, so Bonsai copied .github:1.".to_owned())
        );
        // One on a file opens it in Files.
        view.update(cx, |view, cx| view.open_annotation("src/lib.rs", 2, cx));
        cx.run_until_parked();
        workspace.read_with(cx, |w, cx| {
            assert_eq!(w.section(), Section::Files);
            let files = w.files_view().unwrap();
            assert_eq!(
                files.read(cx).selected().map(std::path::PathBuf::as_path),
                Some(std::path::Path::new("src/lib.rs"))
            );
        });
        cx.dispatch_action(commands::ShowRuns);
        cx.run_until_parked();
        view.update(cx, |view, cx| view.toggle_log("22".into(), cx));
        assert!(view.read_with(cx, |view, _| view.open_log().is_none()));
        view.update(cx, |view, cx| view.rerun(true, cx));
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| {
            view.notice().unwrap().starts_with("Started again")
        }));
        view.update(cx, |view, cx| view.select(9, cx));
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.jobs().unwrap()[0].name, "publish");
            assert!(view.notice().is_none());
            let names: Vec<_> = view.workflows().iter().map(|w| w.name.as_str()).collect();
            assert_eq!(names, ["Release"]);
        });
        let release = view.read_with(cx, |view, _| view.workflows()[0].clone());
        view.update_in(cx, |view, window, cx| view.start(&release, window, cx));
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |view, _| view.notice().map(str::to_owned)),
            Some("Started Release on main. It shows here once the host queues it.".to_owned())
        );
    }

    /// Canned answers, keeping each request's method, URL and body.
    struct Sent {
        canned: Canned,
        sent: std::sync::Mutex<Vec<(bonsai_providers::Method, String, Vec<u8>)>>,
    }

    impl HttpClient for Sent {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
            self.sent.lock().unwrap().push((
                request.method,
                request.url.clone(),
                request.body.clone(),
            ));
            self.canned.send(request)
        }
    }

    impl Sent {
        fn new(canned: Vec<(&'static str, String)>) -> Arc<Self> {
            Arc::new(Self {
                canned: Canned(canned),
                sent: std::sync::Mutex::new(Vec::new()),
            })
        }

        /// The JSON body of the last request to a URL containing `key`.
        fn body(&self, key: &str) -> Option<serde_json::Value> {
            self.sent
                .lock()
                .unwrap()
                .iter()
                .rev()
                .find(|(method, url, _)| {
                    *method == bonsai_providers::Method::Post && url.contains(key)
                })
                .map(|(_, _, body)| serde_json::from_slice(body).unwrap_or_default())
        }
    }

    #[gpui_kit::test]
    fn asks_for_a_workflows_inputs_as_the_branch_has_them(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        let workflows = local.join(".github/workflows");
        std::fs::create_dir_all(&workflows).unwrap();
        std::fs::write(
            workflows.join("deploy.yml"),
            "on:\n  workflow_dispatch:\n    inputs:\n      environment:\n        description: Where to\n        required: true\n      level:\n        type: choice\n        options: [info, debug]\n        default: info\n      dry_run:\n        type: boolean\n        default: true\n",
        )
        .unwrap();
        git(&local, &["add", "--all"]);
        git(&local, &["commit", "-q", "-m", "Deploy workflow"]);
        // Edited but not committed: the branch's version is what runs.
        std::fs::write(
            workflows.join("deploy.yml"),
            "on:\n  workflow_dispatch:\n    inputs:\n      other:\n",
        )
        .unwrap();
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let client = Sent::new(vec![
            ("/actions/runs?per_page=30", r#"{"workflow_runs":[]}"#.to_owned()),
            (
                "/actions/workflows?per_page=100",
                r#"{"workflows":[{"id":13,"name":"Deploy","path":".github/workflows/deploy.yml","state":"active"}]}"#
                    .to_owned(),
            ),
            ("/actions/workflows/13/dispatches", String::new()),
        ]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowRuns);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.runs_view()).unwrap();
        let deploy = view.read_with(cx, |view, _| view.workflows()[0].clone());
        view.update_in(cx, |view, window, cx| view.start(&deploy, window, cx));
        cx.run_until_parked();
        let sheet = view.read_with(cx, |view, _| view.inputs_sheet().cloned().unwrap());
        sheet.read_with(cx, |sheet, _| {
            let names: Vec<_> = sheet
                .request()
                .inputs
                .iter()
                .map(|i| i.name.as_str())
                .collect();
            assert_eq!(names, ["environment", "level", "dry_run"]);
            assert_eq!(sheet.request().branch, "main");
            assert!(!sheet.request().variables);
        });
        // The required input is empty, so it doesn't start yet.
        sheet.update(cx, crate::run_inputs_sheet::RunInputsSheet::submit);
        assert_eq!(
            sheet.read_with(cx, |sheet, _| sheet.error().map(ToString::to_string)),
            Some("environment is required.".to_owned())
        );
        let environment = sheet.read_with(cx, |sheet, _| sheet.text_input(0).cloned().unwrap());
        environment.update_in(cx, |input, window, cx| {
            input.set_value("staging", window, cx);
        });
        sheet.update(cx, |sheet, cx| {
            sheet.choose(1, 1, cx);
            sheet.set_bool(2, false, cx);
            sheet.submit(cx);
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.inputs_sheet().is_none()));
        assert_eq!(
            client.body("/dispatches"),
            Some(serde_json::json!({
                "ref": "main",
                "inputs": { "environment": "staging", "level": "debug", "dry_run": "false" }
            }))
        );
        assert_eq!(
            view.read_with(cx, |view, _| view.notice().map(str::to_owned)),
            Some("Started Deploy on main. It shows here once the host queues it.".to_owned())
        );
    }

    #[gpui_kit::test]
    fn runs_a_gitlab_manual_job_and_a_pipeline_with_variables(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://gitlab.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        let mut accounts = Accounts::load(accounts_path(&root), store.clone());
        accounts
            .add(
                Connected {
                    account: Account {
                        kind: ProviderKind::GitLab,
                        host: "gitlab.com".into(),
                        api_url: "https://gitlab.com/api/v4".into(),
                        username: "ada".into(),
                        display_name: None,
                        avatar_url: None,
                    },
                    method: SignInMethod::Token,
                },
                &Secret::new("t"),
            )
            .unwrap();
        let client = Sent::new(vec![
            (
                "/pipelines?per_page=30",
                r#"[{"id":500,"iid":41,"status":"manual","ref":"main","sha":"def456","source":"push",
   "created_at":"2026-12-01T09:00:00.000Z","web_url":"https://gitlab.com/ada/engine/-/pipelines/500"}]"#
                    .to_owned(),
            ),
            (
                "/pipelines/500/jobs",
                r#"[{"id":9,"name":"build","status":"success","web_url":"https://gitlab.com/ada/engine/-/jobs/9"},
  {"id":10,"name":"deploy","status":"manual","web_url":"https://gitlab.com/ada/engine/-/jobs/10"}]"#
                    .to_owned(),
            ),
            ("/jobs/10/play", r#"{"id":10,"status":"pending"}"#.to_owned()),
            ("engine/pipeline", r#"{"id":501,"status":"created"}"#.to_owned()),
        ]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowRuns);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.runs_view()).unwrap();
        view.read_with(cx, |view, _| {
            assert_eq!(
                view.selected().unwrap().state,
                bonsai_providers::CheckState::Manual
            );
            let states: Vec<_> = view.jobs().unwrap().iter().map(|j| j.state).collect();
            assert_eq!(
                states,
                [
                    bonsai_providers::CheckState::Success,
                    bonsai_providers::CheckState::Manual
                ]
            );
        });
        view.update(cx, |view, cx| view.play("10".into(), cx));
        assert_eq!(
            view.read_with(cx, |view, _| view.playing().map(str::to_owned)),
            Some("10".to_owned())
        );
        cx.run_until_parked();
        assert!(client.body("/jobs/10/play").is_some());
        assert!(view.read_with(cx, |view, _| {
            view.playing().is_none() && view.notice().unwrap().starts_with("Started.")
        }));

        // GitLab takes variables, so Run asks for them even with no inputs.
        let pipeline = view.read_with(cx, |view, _| view.workflows()[0].clone());
        view.update_in(cx, |view, window, cx| view.start(&pipeline, window, cx));
        cx.run_until_parked();
        let sheet = view.read_with(cx, |view, _| view.inputs_sheet().cloned().unwrap());
        let (key, value) = sheet.read_with(cx, |sheet, _| {
            assert!(sheet.request().variables && sheet.request().inputs.is_empty());
            sheet.variable_inputs()[0].clone()
        });
        key.update_in(cx, |input, window, cx| {
            input.set_value("DEPLOY_TO", window, cx);
        });
        value.update_in(cx, |input, window, cx| {
            input.set_value("staging", window, cx);
        });
        sheet.update(cx, crate::run_inputs_sheet::RunInputsSheet::submit);
        cx.run_until_parked();
        assert_eq!(
            client.body("engine/pipeline"),
            Some(serde_json::json!({
                "ref": "main",
                "variables": [{ "key": "DEPLOY_TO", "value": "staging" }]
            }))
        );
    }

    #[gpui_kit::test]
    fn approves_a_github_run_waiting_on_an_environment(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let client = Sent::new(vec![
            (
                "/pending_deployments",
                r#"[{"environment":{"id":161171787,"name":"production"},"wait_timer":0,
  "current_user_can_approve":true,"reviewers":[{"type":"Team","reviewer":{"name":"Ops","slug":"ops"}}]}]"#
                    .to_owned(),
            ),
            (
                "/actions/runs/12/jobs",
                r#"{"total_count":2,"jobs":[
  {"id":1,"name":"build","status":"completed","conclusion":"success","html_url":null},
  {"id":2,"name":"deploy","status":"waiting","conclusion":null,"html_url":null}]}"#
                    .to_owned(),
            ),
            (
                "/actions/runs/12/artifacts",
                r#"{"total_count":0,"artifacts":[]}"#.to_owned(),
            ),
            (
                "/actions/runs?",
                r#"{"total_count":1,"workflow_runs":[
  {"id":12,"name":"Deploy","display_title":"Ship 2.0","head_branch":"main","head_sha":"abc123",
   "event":"push","status":"waiting","conclusion":null,"created_at":"2026-12-02T09:00:00Z",
   "html_url":"https://github.com/ada/engine/actions/runs/12","actor":{"login":"grace"}}]}"#
                    .to_owned(),
            ),
            ("/actions/workflows", r#"{"workflows":[]}"#.to_owned()),
        ]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowRuns);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.runs_view()).unwrap();
        view.read_with(cx, |view, _| {
            assert!(view.selected().unwrap().awaiting_approval);
            let approvals = view.pending_approvals();
            assert_eq!(approvals.len(), 1);
            assert_eq!(approvals[0].environment, "production");
            assert_eq!(approvals[0].reviewers, ["ops"]);
        });
        view.update(cx, |view, cx| {
            view.review_deployments(true, "Ship it".into(), cx);
        });
        assert_eq!(view.read_with(cx, |view, _| view.reviewing()), Some(true));
        cx.run_until_parked();
        assert_eq!(
            client.body("/pending_deployments"),
            Some(serde_json::json!({
                "environment_ids": [161_171_787],
                "state": "approved",
                "comment": "Ship it"
            }))
        );
        view.read_with(cx, |view, _| {
            assert_eq!(view.reviewing(), None);
            assert_eq!(
                view.notice(),
                Some("Approved. The deployment starts in a moment.")
            );
        });
    }

    #[gpui_kit::test]
    fn lists_releases_and_deletes_one(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let releases = r#"[
  {"id":71,"tag_name":"v1.2.0","name":"Engine 1.2","body":"Faster","draft":false,"prerelease":false,
   "published_at":"2026-12-01T10:00:00Z","author":{"login":"ada"},
   "html_url":"https://github.com/ada/engine/releases/tag/v1.2.0","assets":[]},
  {"id":70,"tag_name":"v1.1.0","name":"Engine 1.1","body":"","draft":false,"prerelease":true,
   "published_at":"2026-11-20T10:00:00Z","author":null,
   "html_url":"https://github.com/ada/engine/releases/tag/v1.1.0","assets":[]}
]"#;
        let client = Canned(vec![
            (
                "uploads.github.com/repos/ada/engine/releases/71/assets?name=notes.txt",
                r#"{"name":"notes.txt","browser_download_url":"https://github.com/ada/engine/releases/download/v1.2.0/notes.txt","size":5,"download_count":0}"#.to_owned(),
            ),
            ("/releases/70", String::new()),
            (
                "/releases/71",
                r#"{"id":71,"tag_name":"v1.2.0","name":"Engine 1.2 final","body":"Faster still","draft":false,"prerelease":false,
   "html_url":"https://github.com/ada/engine/releases/tag/v1.2.0","assets":[]}"#
                    .to_owned(),
            ),
            ("/releases?per_page=30", releases.to_owned()),
        ]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: Arc::new(client),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowReleases);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.releases_view()).unwrap();
        view.read_with(cx, |view, _| {
            assert_eq!(view.releases().len(), 2);
            assert_eq!(view.selected().unwrap().name, "Engine 1.2");
        });
        view.update(cx, |view, cx| {
            view.select("v1.1.0", cx);
            view.confirm_delete(true, cx);
            view.delete(cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.releases().len(), 1);
            assert_eq!(view.selected().unwrap().tag, "v1.2.0");
            assert_eq!(
                view.notice(),
                Some("Deleted Engine 1.1. Tag v1.1.0 is still there.")
            );
            assert!(view.can_upload());
        });

        // Attach a file to the selected release.
        let file = root.join("notes.txt");
        std::fs::write(&file, "hello").unwrap();
        view.update(cx, |view, cx| view.upload(vec![file], cx));
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            let release = view.selected().unwrap();
            assert_eq!(release.assets.len(), 1);
            assert_eq!(release.assets[0].name, "notes.txt");
            assert_eq!(view.notice(), Some("Attached 1 file to Engine 1.2."));
        });

        // Edit… opens the release sheet on it, and saving shows the change.
        view.update(cx, crate::releases_view::ReleasesView::edit);
        cx.run_until_parked();
        let sheet = workspace
            .read_with(cx, |w, _| w.release_sheet().cloned())
            .unwrap();
        sheet.read_with(cx, |sheet, cx| {
            assert!(matches!(
                sheet.mode(),
                crate::release_sheet::Mode::Edit(release) if release.tag == "v1.2.0"
            ));
            assert_eq!(sheet.notes(cx), "Faster");
        });
        sheet.update(cx, crate::release_sheet::ReleaseSheet::submit);
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.selected().unwrap().name, "Engine 1.2 final");
            assert_eq!(view.releases().len(), 1);
        });
    }

    #[gpui_kit::test]
    fn reads_the_inbox_and_opens_a_pull_request(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let notifications = r#"[
  {"id":"11","reason":"review_requested","updated_at":"2026-12-02T09:00:00Z",
   "subject":{"title":"Add the sync bar","url":"https://api.github.com/repos/ada/engine/pulls/42","type":"PullRequest"}},
  {"id":"12","reason":"mention","updated_at":"2026-12-01T09:00:00Z",
   "subject":{"title":"Crash on open","url":"https://api.github.com/repos/ada/engine/issues/7","type":"Issue"}},
  {"id":"13","reason":"subscribed","updated_at":"2026-11-30T09:00:00Z",
   "subject":{"title":"v1.2","url":"https://api.github.com/repos/ada/engine/releases/9","type":"Release"}}
]"#;
        let client = Canned(vec![
            ("/notifications/threads/", String::new()),
            ("/notifications?per_page=50", notifications.to_owned()),
        ]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: Arc::new(client),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        // Read in the background, so the sidebar can count them.
        let inbox = workspace.read_with(cx, |w, _| w.inbox_view()).unwrap();
        inbox.read_with(cx, |inbox, _| assert_eq!(inbox.unread(), 3));
        cx.dispatch_action(commands::ShowInbox);
        cx.run_until_parked();
        inbox.read_with(cx, |inbox, _| {
            assert_eq!(inbox.notifications().len(), 3);
            assert_eq!(inbox.selected().unwrap().title, "Add the sync bar");
        });
        // Marking the middle one read moves on to the next.
        inbox.update(cx, |inbox, cx| {
            inbox.select("12", cx);
            inbox.mark_read(vec!["12".to_owned()], cx);
        });
        cx.run_until_parked();
        inbox.read_with(cx, |inbox, _| {
            let ids: Vec<&str> = inbox
                .notifications()
                .iter()
                .map(|n| n.id.as_str())
                .collect();
            assert_eq!(ids, ["11", "13"]);
            assert_eq!(inbox.selected().unwrap().id, "13");
        });
        inbox.update(cx, |inbox, cx| {
            inbox.select("11", cx);
            inbox.open(cx);
        });
        cx.run_until_parked();
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.section(), Section::PullRequests);
        });
        inbox.read_with(cx, |inbox, _| {
            assert_eq!(inbox.notifications().len(), 1);
        });
        inbox.update(cx, InboxView::mark_all_read);
        cx.run_until_parked();
        inbox.read_with(cx, |inbox, _| {
            assert_eq!(inbox.notifications(), []);
            assert!(inbox.selected().is_none());
        });
    }

    #[gpui_kit::test]
    fn keeps_what_was_read_in_a_bitbucket_inbox_here(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://bitbucket.org/analytical/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        let mut accounts = Accounts::load(accounts_path(&root), store.clone());
        accounts
            .add(
                Connected {
                    account: Account {
                        kind: ProviderKind::Bitbucket,
                        host: "bitbucket.org".into(),
                        api_url: "https://api.bitbucket.org/2.0".into(),
                        username: "ada".into(),
                        display_name: None,
                        avatar_url: None,
                    },
                    method: SignInMethod::Token,
                },
                &Secret::new("t"),
            )
            .unwrap();
        // Grace's pull request 7 asks Ada for a review.
        let pulls = r#"{"values":[{"id":7,"title":"Tabs","state":"OPEN",
  "author":{"uuid":"{g-2}","display_name":"Grace"},
  "source":{"branch":{"name":"tabs"}},
  "destination":{"branch":{"name":"main"},"repository":{"full_name":"analytical/engine"}},
  "reviewers":[{"uuid":"{a-1}"}],"participants":[],
  "created_on":"2026-12-01T09:00:00.000000+00:00","updated_on":"2026-12-01T09:00:00.000000+00:00",
  "links":{"html":{"href":"https://bitbucket.org/analytical/engine/pull-requests/7"}}}]}"#;
        let client = Arc::new(Canned(vec![
            (
                "api.bitbucket.org/2.0/user",
                r#"{"username":"ada","uuid":"{a-1}"}"#.into(),
            ),
            ("/engine/pullrequests?state=OPEN&pagelen=50", pulls.into()),
        ]));
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client,
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        let inbox = workspace.read_with(cx, |w, _| w.inbox_view()).unwrap();
        inbox.read_with(cx, |inbox, _| {
            assert_eq!(inbox.unread(), 1);
            let n = &inbox.notifications()[0];
            assert_eq!((n.number, n.reason.as_str()), (Some(7), "Review requested"));
        });
        inbox.update(cx, |inbox, cx| {
            inbox.mark_read(vec!["analytical/engine#7".to_owned()], cx);
        });
        cx.run_until_parked();
        inbox.read_with(cx, |inbox, _| {
            assert_eq!(inbox.unread(), 0);
            assert_eq!(inbox.notice(), None);
        });
        // Read again, Bitbucket lists it unchanged: it stays read.
        inbox.update(cx, InboxView::load);
        cx.run_until_parked();
        inbox.read_with(cx, |inbox, _| assert_eq!(inbox.unread(), 0));
        let kept = crate::inbox_reads::InboxReads::path(&accounts_path(&root));
        assert!(
            std::fs::read_to_string(kept)
                .unwrap()
                .contains("analytical/engine#7")
        );
    }

    #[gpui_kit::test]
    fn opens_notifications_from_every_repository(cx: &mut TestAppContext) {
        use gpui_kit::AppContext as _;

        use crate::{global_inbox::GlobalInbox, inbox_view::InboxScope};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let engine = root.join("engine");
        let notes = root.join("notes");
        for path in [&engine, &notes] {
            Repository::init(&Git::locate(None).unwrap(), path, Some("main")).unwrap();
            git(path, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        }
        git(
            &engine,
            &["remote", "add", "origin", "git@github.com:ada/engine.git"],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let inbox_json = r#"[
  {"id":"31","reason":"review_requested","updated_at":"2026-12-08T10:00:00Z",
   "repository":{"full_name":"ada/engine","html_url":"https://github.com/ada/engine"},
   "subject":{"title":"Add the sync bar","url":"https://api.github.com/repos/ada/engine/pulls/42","type":"PullRequest"}},
  {"id":"32","reason":"mention","updated_at":"2026-12-07T10:00:00Z",
   "repository":{"full_name":"kernel/graph","html_url":"https://github.com/kernel/graph"},
   "subject":{"title":"Crash on open","url":"https://api.github.com/repos/kernel/graph/issues/7","type":"Issue"}}
]"#;
        let env = HostedEnv {
            accounts_path: accounts_path(&root),
            store,
            client: Arc::new(Canned(vec![
                ("/notifications/threads/", String::new()),
                ("api.github.com/notifications?", inbox_json.to_owned()),
                ("/repos/ada/engine/notifications", "[]".to_owned()),
            ])),
        };
        let global = cx.update(|cx| {
            let env = env.clone();
            let inbox = cx.new(|_| GlobalInbox::new(env, Arc::new(std::time::Instant::now)));
            crate::global_inbox::set(inbox.clone(), cx);
            inbox
        });
        global.update(cx, GlobalInbox::tick);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(env, cx);
            workspace.open_path(&engine, true, cx).unwrap();
            workspace.open_path(&notes, true, cx).unwrap();
            workspace.scan_inbox_clones(cx);
        });
        cx.run_until_parked();
        assert_eq!(global.read_with(cx, |inbox, _| inbox.unread()), 2);

        // A repository with no host lists every account's notifications.
        cx.dispatch_action(commands::ShowInbox);
        cx.run_until_parked();
        let inbox = workspace.read_with(cx, |w, _| w.inbox_view()).unwrap();
        inbox.read_with(cx, |inbox, _| {
            assert_eq!(inbox.scope(), InboxScope::Everywhere);
        });
        let everywhere = workspace.read_with(cx, |w, _| w.everywhere_view()).unwrap();
        let item = |id: &str| ("github.com/ada".to_owned(), id.to_owned());
        everywhere.read_with(cx, |view, cx| {
            let inbox = view.inbox().read(cx);
            let pull = inbox.find("github.com/ada", "31").unwrap();
            let issue = inbox.find("github.com/ada", "32").unwrap();
            assert_eq!(view.local_path(pull), Some(&engine));
            assert_eq!(view.local_path(issue), None);
            assert_eq!(view.selected_id(), Some(&item("31")));
        });

        // One that isn't cloned here only shows what can be done.
        everywhere.update(cx, |view, cx| view.open(&item("32"), cx));
        cx.run_until_parked();
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.section(), Section::Inbox);
        });

        // One that is opens its tab at the pull request, read.
        everywhere.update(cx, |view, cx| view.open(&item("31"), cx));
        cx.run_until_parked();
        workspace.read_with(cx, |workspace, cx| {
            assert_eq!(workspace.section(), Section::PullRequests);
            let tab = &workspace.tabs[workspace.active];
            assert_eq!(tab.model.read(cx).repository().root(), engine.as_path());
        });
        assert_eq!(global.read_with(cx, |inbox, _| inbox.unread()), 1);
    }

    /// Every account's inbox, as `opens_notifications_from_every_repository`
    /// reads it, for repositories at `root`, with the account added only
    /// when `signed_in`.
    fn everywhere_env(
        cx: &mut TestAppContext,
        root: &std::path::Path,
        signed_in: bool,
    ) -> (HostedEnv, Arc<dyn TokenStore>) {
        use gpui_kit::AppContext as _;

        use crate::global_inbox::GlobalInbox;
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        if signed_in {
            ada(root, &store);
        }
        let inbox_json = r#"[
  {"id":"31","reason":"review_requested","updated_at":"2026-12-08T10:00:00Z",
   "repository":{"full_name":"ada/engine","html_url":"https://github.com/ada/engine"},
   "subject":{"title":"Add the sync bar","url":"https://api.github.com/repos/ada/engine/pulls/42","type":"PullRequest"}},
  {"id":"32","reason":"mention","updated_at":"2026-12-07T10:00:00Z",
   "repository":{"full_name":"kernel/graph","html_url":"https://github.com/kernel/graph"},
   "subject":{"title":"Crash on open","url":"https://api.github.com/repos/kernel/graph/issues/7","type":"Issue"}}
]"#;
        let env = HostedEnv {
            accounts_path: accounts_path(root),
            store: store.clone(),
            client: Arc::new(Canned(vec![
                ("/notifications/threads/", String::new()),
                ("api.github.com/notifications?", inbox_json.to_owned()),
                ("/repos/ada/engine/notifications", "[]".to_owned()),
            ])),
        };
        let global = cx.update(|cx| {
            let env = env.clone();
            let inbox = cx.new(|_| GlobalInbox::new(env, Arc::new(std::time::Instant::now)));
            crate::global_inbox::set(inbox.clone(), cx);
            inbox
        });
        global.update(cx, GlobalInbox::tick);
        (env, store)
    }

    /// The Inbox shows Everywhere's list in place of a repository's it
    /// can't read, and its own once it can: the keyboard goes with the
    /// list that draws. Before, it stayed on Everywhere's, no longer
    /// drawn, and GPUI dropped every command from then on.
    #[gpui_kit::test]
    fn the_inbox_keyboard_follows_a_scope_that_changes_by_itself(cx: &mut TestAppContext) {
        use crate::inbox_view::InboxScope;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let engine = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &engine, Some("main")).unwrap();
        git(&engine, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &engine,
            &["remote", "add", "origin", "git@github.com:ada/engine.git"],
        );
        // No account yet: the repository's inbox can't be read.
        let (env, store) = everywhere_env(cx, &root, false);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(env, cx);
            workspace.open_path(&engine, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowInbox);
        cx.run_until_parked();
        let inbox = workspace.read_with(cx, |w, _| w.inbox_view()).unwrap();
        let everywhere = workspace.read_with(cx, |w, _| w.everywhere_view()).unwrap();
        let scope = |cx: &mut gpui_kit::VisualTestContext| inbox.read_with(cx, |i, _| i.scope());
        let on_everywhere = |cx: &mut gpui_kit::VisualTestContext| {
            cx.update(|window, cx| everywhere.read(cx).list_focused(window))
        };
        let on_own = |cx: &mut gpui_kit::VisualTestContext| {
            cx.update(|window, cx| inbox.read(cx).own_list_focused(window))
        };
        assert_eq!(scope(cx), InboxScope::Everywhere);
        assert!(on_everywhere(cx));

        // An account is connected: the repository's own list shows, and
        // takes the keyboard.
        ada(&root, &store);
        // The Inbox reads again, and the workspace sees the accounts as
        // they are.
        let reload = |cx: &mut gpui_kit::VisualTestContext| {
            inbox.update(cx, crate::inbox_view::InboxView::load);
            workspace.update(cx, |w, cx| {
                *w.connected.borrow_mut() = None;
                cx.notify();
            });
            cx.run_until_parked();
        };
        reload(cx);
        assert_eq!(scope(cx), InboxScope::Repository);
        assert!(on_own(cx));
        assert!(!on_everywhere(cx));
        // The app's commands still work.
        let section =
            |cx: &mut gpui_kit::VisualTestContext| workspace.read_with(cx, |w, _| w.section());
        cx.dispatch_action(commands::ShowChanges);
        cx.run_until_parked();
        assert_eq!(section(cx), Section::Changes);
        cx.dispatch_action(commands::ShowInbox);
        cx.run_until_parked();
        assert!(on_own(cx));

        // And back: Everywhere's list draws in the Inbox's pane, and takes
        // the keyboard from it, so the arrow keys move through it.
        std::fs::remove_file(accounts_path(&root)).unwrap();
        reload(cx);
        assert_eq!(scope(cx), InboxScope::Everywhere);
        assert!(on_everywhere(cx));
        assert!(!on_own(cx));

        // The app's commands still work.
        cx.dispatch_action(commands::ShowChanges);
        cx.run_until_parked();
        assert_eq!(section(cx), Section::Changes);
    }

    /// Everywhere's list is one view every tab's Inbox shows: a tab
    /// switched to that shows it keeps the keyboard on it.
    #[gpui_kit::test]
    fn everywhere_keeps_the_keyboard_from_tab_to_tab(cx: &mut TestAppContext) {
        use crate::inbox_view::InboxScope;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let notes = root.join("notes");
        let drafts = root.join("drafts");
        for path in [&notes, &drafts] {
            Repository::init(&Git::locate(None).unwrap(), path, Some("main")).unwrap();
            git(path, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        }
        let (env, _store) = everywhere_env(cx, &root, true);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(env, cx);
            workspace.open_path(&notes, true, cx).unwrap();
            workspace.open_path(&drafts, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowInbox);
        cx.run_until_parked();
        let everywhere = workspace.read_with(cx, |w, _| w.everywhere_view()).unwrap();
        let on_everywhere = |cx: &mut gpui_kit::VisualTestContext| {
            cx.update(|window, cx| everywhere.read(cx).list_focused(window))
        };
        assert!(on_everywhere(cx));
        let active =
            |cx: &mut gpui_kit::VisualTestContext| workspace.read_with(cx, |w, _| w.active);
        let before = active(cx);
        cx.dispatch_action(commands::NextTab);
        cx.run_until_parked();
        assert_ne!(active(cx), before);
        workspace.read_with(cx, |w, cx| {
            assert_eq!(w.section(), Section::Inbox);
            let inbox = w.inbox_view().unwrap();
            assert_eq!(inbox.read(cx).scope(), InboxScope::Everywhere);
        });
        assert!(on_everywhere(cx));
        // So ↓ moves through it.
        let item = |id: &str| ("github.com/ada".to_owned(), id.to_owned());
        assert_eq!(
            everywhere.read_with(cx, |view, _| view.selected_id().cloned()),
            Some(item("31"))
        );
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert_eq!(
            everywhere.read_with(cx, |view, _| view.selected_id().cloned()),
            Some(item("32"))
        );
    }

    #[gpui_kit::test]
    fn marks_commits_in_history_with_their_ci(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        let first = git(&local, &["rev-parse", "HEAD"]).trim().to_owned();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Next"]);
        let second = git(&local, &["rev-parse", "HEAD"]).trim().to_owned();
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let run = |id: u64, sha: &str, status: &str, conclusion: &str| {
            format!(
                r#"{{"id":{id},"name":"CI","head_branch":"main","head_sha":"{sha}","event":"push","status":"{status}","conclusion":{conclusion},"created_at":"2026-12-01T09:00:00Z","html_url":"https://github.com/ada/engine/actions/runs/{id}"}}"#
            )
        };
        let runs = format!(
            r#"{{"workflow_runs":[{},{},{}]}}"#,
            run(3, &second, "in_progress", "null"),
            run(2, &first, "completed", r#""success""#),
            run(1, &first, "completed", r#""failure""#),
        );
        let client = Canned(vec![("/actions/runs?per_page=30", runs)]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: Arc::new(client),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowHistory);
        cx.run_until_parked();
        let history = workspace.read_with(cx, |w, _| w.history_view()).unwrap();
        history.read_with(cx, |history, _| {
            assert_eq!(
                history.ci_state(&bonsai_git::Oid::new(first.clone())),
                Some(bonsai_providers::CheckState::Failure)
            );
            assert_eq!(
                history.ci_state(&bonsai_git::Oid::new(second.clone())),
                Some(bonsai_providers::CheckState::Pending)
            );
        });
    }

    #[gpui_kit::test]
    fn assigns_issues_and_filters_to_mine(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let issue = |number: u64, assignees: &str| {
            format!(
                r#"{{"number":{number},"title":"Issue {number}","body":null,"user":{{"login":"linus"}},"state":"open","labels":[],"assignees":[{assignees}],"comments":0,"created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-12T09:00:00Z","html_url":"https://github.com/ada/engine/issues/{number}"}}"#
            )
        };
        let client = Canned(vec![
            (
                "/assignees",
                r#"[{"login":"ada"},{"login":"grace"}]"#.to_owned(),
            ),
            (
                "/repos/ada/engine/issues?",
                format!("[{},{}]", issue(5, r#"{"login":"Ada"}"#), issue(4, "")),
            ),
            ("/issues/4", "{}".to_owned()),
        ]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: Arc::new(client),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowIssues);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |view, cx| view.set_involves(Involves::Assigned, cx));
        let shown = view.read_with(cx, |view, _| {
            view.shown().iter().map(|i| i.number).collect::<Vec<_>>()
        });
        assert_eq!(shown, [5]);
        view.update(cx, |view, cx| {
            view.set_involves(Involves::Everyone, cx);
            view.select(4, cx);
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.can_assign()));
        // Who can be assigned is read as the menu opens.
        view.update(cx, HostedView::load_assignee_choices);
        cx.run_until_parked();
        let choices = |cx: &mut gpui_kit::VisualTestContext| {
            view.read_with(cx, |view, _| {
                view.assignee_choices(view.selected().unwrap())
                    .into_iter()
                    .map(|(name, _, on)| (name, on))
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(
            choices(cx),
            [("ada".to_owned(), false), ("grace".to_owned(), false)]
        );
        view.update(cx, |view, cx| view.toggle_assignee("grace", cx));
        cx.run_until_parked();
        assert_eq!(
            choices(cx),
            [("grace".to_owned(), true), ("ada".to_owned(), false)]
        );
        view.update(cx, |view, cx| view.toggle_assignee("grace", cx));
        cx.run_until_parked();
        let assigned = view.read_with(cx, |view, _| view.selected().unwrap().assignees.clone());
        assert_eq!(assigned, Vec::<String>::new());

        // Assigning changes what Assigned to Me shows.
        view.update(cx, |view, cx| view.set_involves(Involves::Assigned, cx));
        view.update(cx, |view, cx| view.toggle_assignee("ada", cx));
        cx.run_until_parked();
        let shown = view.read_with(cx, |view, _| {
            view.shown().iter().map(|i| i.number).collect::<Vec<_>>()
        });
        assert_eq!(shown, [5, 4]);
    }

    #[gpui_kit::test]
    fn edits_and_deletes_own_comments(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let client = Canned(vec![
            ("/reactions", "[]".to_owned()),
            ("/issues/comments/", "{}".to_owned()),
            (
                "/issues/4/comments",
                r#"[{"id":901,"user":{"login":"ada","type":"User"},"body":"Mine","created_at":"2026-11-12T09:00:00Z"},{"id":902,"user":{"login":"linus","type":"User"},"body":"Theirs","created_at":"2026-11-12T10:00:00Z"}]"#.to_owned(),
            ),
            (
                "/repos/ada/engine/issues?",
                r#"[{"number":4,"title":"Crash","body":null,"user":{"login":"linus"},"state":"open","labels":[],"comments":2,"created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-12T09:00:00Z","html_url":"https://github.com/ada/engine/issues/4"}]"#.to_owned(),
            ),
        ]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: Arc::new(client),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowIssues);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |view, cx| view.select(4, cx));
        cx.run_until_parked();
        let comments = |cx: &mut gpui_kit::VisualTestContext| {
            view.read_with(cx, |view, _| match view.conversation(4) {
                Some(crate::hosted::Conversation::Loaded(comments)) => comments
                    .iter()
                    .map(|c| (c.body.clone(), view.can_edit_comment(c)))
                    .collect::<Vec<_>>(),
                _ => Vec::new(),
            })
        };
        assert_eq!(
            comments(cx),
            [("Mine".to_owned(), true), ("Theirs".to_owned(), false)]
        );
        view.update_in(cx, |view, window, cx| view.edit_comment("901", window, cx));
        let editor = view.read_with(cx, |view, _| view.comment_edit().unwrap().1.clone());
        assert_eq!(editor.read_with(cx, |e, _| e.value().to_string()), "Mine");
        editor.update_in(cx, |e, window, cx| e.set_value("Edited", window, cx));
        view.update(cx, crate::hosted::HostedView::save_comment_edit);
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.comment_edit().is_none()));
        assert_eq!(comments(cx)[0].0, "Edited");
        // Anyone's comment takes a reaction.
        view.update(cx, |view, cx| view.toggle_reaction("902", "heart", cx));
        cx.run_until_parked();
        let hearts = view.read_with(cx, |view, _| match view.conversation(4) {
            Some(crate::hosted::Conversation::Loaded(comments)) => comments[1].reactions.clone(),
            _ => Vec::new(),
        });
        assert_eq!(hearts.len(), 1);
        assert_eq!((hearts[0].content.as_str(), hearts[0].count), ("heart", 1));
        assert!(view.read_with(cx, |view, _| view.reacted("902", "heart")));
        view.update(cx, |view, cx| view.confirm_delete_comment(Some("901"), cx));
        assert_eq!(
            view.read_with(cx, |view, _| view
                .confirming_delete_comment()
                .map(str::to_owned)),
            Some("901".to_owned())
        );
        view.update(cx, crate::hosted::HostedView::delete_comment);
        cx.run_until_parked();
        assert_eq!(comments(cx), [("Theirs".to_owned(), false)]);
        let count = view.read_with(cx, |view, _| view.selected().unwrap().comments);
        assert_eq!(count, Some(1));
    }

    #[gpui_kit::test]
    fn puts_issues_in_milestones(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let client = Canned(vec![
            (
                "/milestones",
                r#"[{"number":3,"title":"1.0","due_on":"2026-12-10T08:00:00Z"},{"number":5,"title":"Later","due_on":null}]"#.to_owned(),
            ),
            (
                "/repos/ada/engine/issues?",
                r#"[{"number":4,"title":"Crash","body":null,"user":{"login":"linus"},"state":"open","labels":[],"milestone":{"number":1,"title":"0.9","due_on":null},"comments":0,"created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-12T09:00:00Z","html_url":"https://github.com/ada/engine/issues/4"}]"#.to_owned(),
            ),
            ("/issues/4", "{}".to_owned()),
        ]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: Arc::new(client),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowIssues);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |view, cx| view.select(4, cx));
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.can_set_milestone()));
        // The milestones are read as the menu opens.
        assert!(view.read_with(cx, |view, _| view.milestones().is_none()));
        view.update(cx, HostedView::load_milestone_choices);
        cx.run_until_parked();
        let titles = |cx: &mut gpui_kit::VisualTestContext| {
            view.read_with(cx, |view, _| {
                view.milestone_choices(view.selected().unwrap())
                    .into_iter()
                    .map(|m| m.title)
                    .collect::<Vec<_>>()
            })
        };
        // Its closed milestone stays a choice, ahead of the open ones.
        assert_eq!(titles(cx), ["0.9", "1.0", "Later"]);
        let one = view.read_with(cx, |view, _| {
            view.milestone_choices(view.selected().unwrap())[1].clone()
        });
        view.update(cx, |view, cx| view.set_milestone(Some(one), cx));
        cx.run_until_parked();
        let current = |cx: &mut gpui_kit::VisualTestContext| {
            view.read_with(cx, |view, _| {
                view.selected()
                    .unwrap()
                    .milestone
                    .as_ref()
                    .map(|m| m.title.clone())
            })
        };
        assert_eq!(current(cx).as_deref(), Some("1.0"));
        assert_eq!(titles(cx), ["1.0", "Later"]);
        view.update(cx, |view, cx| view.set_milestone(None, cx));
        cx.run_until_parked();
        assert_eq!(current(cx), None);
    }

    #[gpui_kit::test]
    fn forks_the_repository_and_adds_it_as_a_remote(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/grace/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let client = Canned(vec![
            ("/pulls?", "[]".to_owned()),
            (
                "/repos/grace/engine/forks",
                r#"{"id":9,"name":"engine","full_name":"ada/engine","owner":{"login":"ada"},"private":false,"description":"","fork":true,"archived":false,"default_branch":"main","clone_url":"https://github.com/ada/engine.git","ssh_url":"git@github.com:ada/engine.git","html_url":"https://github.com/ada/engine","updated_at":"2026-11-10T09:00:00Z"}"#.to_owned(),
            ),
        ]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: Arc::new(client),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        assert!(view.read_with(cx, HostedView::can_fork));
        cx.dispatch_action(commands::ForkRepository);
        cx.run_until_parked();
        assert_eq!(
            git(&local, &["remote", "get-url", "ada"]),
            "https://github.com/ada/engine.git"
        );
        view.read_with(cx, |view, cx| {
            let (ok, text) = view.fork_notice().unwrap();
            assert!(ok, "{text}");
            assert!(text.contains("ada/engine"));
            assert!(!view.can_fork(cx), "a remote points at the fork now");
        });
    }

    #[gpui_kit::test]
    fn lists_a_pull_requests_commits_and_shows_local_ones_in_history(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &["commit", "-q", "--allow-empty", "-m", "Add the sync bar"],
        );
        let sha = git(&local, &["rev-parse", "HEAD"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let client = Canned(vec![
            (
                "/pulls?",
                format!("[{}]", pull(7, "feature/sync", "ada/engine", false)),
            ),
            (
                "/pulls/7/commits",
                format!(
                    r#"[{{"sha":"{sha}","html_url":null,"commit":{{"message":"Add the sync bar","author":{{"name":"Ada","date":"2026-11-16T09:00:00Z"}}}},"author":{{"login":"ada"}}}}]"#
                ),
            ),
        ]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: Arc::new(client),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |view, cx| {
            view.show_section(crate::hosted::DetailSection::Commits, cx);
        });
        cx.run_until_parked();
        let commit = view.read_with(cx, |view, _| {
            let Some(crate::hosted::Commits::Loaded(commits)) = view.commits(7) else {
                panic!("commits load");
            };
            assert_eq!(commits.len(), 1);
            assert_eq!(commits[0].title, "Add the sync bar");
            assert_eq!(commits[0].author, "ada");
            commits[0].clone()
        });
        // Leaving the commits before Git answers drops the click.
        view.update(cx, |view, cx| {
            view.open_commit(&commit, cx);
            view.show_section(crate::hosted::DetailSection::Conversation, cx);
        });
        cx.run_until_parked();
        workspace.read_with(cx, |w, _| assert_ne!(w.section(), Section::History));
        view.update(cx, |view, cx| {
            view.show_section(crate::hosted::DetailSection::Commits, cx);
            view.open_commit(&commit, cx);
        });
        cx.run_until_parked();
        workspace.read_with(cx, |w, _| assert_eq!(w.section(), Section::History));
        let history = workspace.read_with(cx, |w, _| w.history_view().unwrap());
        history.read_with(cx, |history, _| {
            let selected = history.selected_commits();
            assert_eq!(selected.len(), 1);
            assert_eq!(selected[0].oid.as_str(), sha);
        });
    }

    #[gpui_kit::test]
    fn shows_the_issue_a_pull_request_closes(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let issue = |number: u64, state: &str| {
            format!(
                r#"{{"number":{number},"title":"Issue {number}","body":null,"user":{{"login":"linus"}},"state":"{state}","labels":[],"comments":0,"created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-12T09:00:00Z","html_url":"https://github.com/ada/engine/issues/{number}"}}"#
            )
        };
        let closing = pull(7, "feature/sync", "ada/engine", false)
            .replace("About **feature/sync**.", "Fixes #51");
        let client = Canned(vec![
            ("/pulls?", format!("[{closing}]")),
            ("/issues?state=open", format!("[{}]", issue(48, "open"))),
            (
                "/issues?state=all",
                format!("[{},{}]", issue(51, "closed"), issue(48, "open")),
            ),
            ("/comments", "[]".to_owned()),
        ]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: Arc::new(client),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |_, cx| {
            cx.emit(crate::hosted::HostedEvent::ShowIssue(51));
        });
        cx.run_until_parked();
        workspace.read_with(cx, |w, _| assert_eq!(w.section(), Section::Issues));
        let issues = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        issues.read_with(cx, |issues, _| {
            let selected = issues.selected().expect("the closed issue is found");
            assert_eq!(selected.number, 51);
            assert_eq!(issues.filter(), bonsai_providers::StateFilter::All);
        });
        // A `#7` in a comment opens in the list that holds it.
        issues.update(cx, |_, cx| {
            cx.emit(crate::hosted::HostedEvent::ShowReference {
                number: 7,
                pull: false,
            });
        });
        cx.run_until_parked();
        workspace.read_with(cx, |w, _| {
            assert_eq!(w.section(), Section::PullRequests);
        });
        view.update(cx, |_, cx| {
            cx.emit(crate::hosted::HostedEvent::ShowReference {
                number: 48,
                pull: false,
            });
        });
        cx.run_until_parked();
        workspace.read_with(cx, |w, _| assert_eq!(w.section(), Section::Issues));
        issues.read_with(cx, |issues, _| {
            assert_eq!(issues.selected().map(|i| i.number), Some(48));
        });
    }

    #[gpui_kit::test]
    fn shows_events_between_comments(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let client = Canned(vec![
            (
                "/pulls?",
                format!("[{}]", pull(7, "feature/sync", "ada/engine", false)),
            ),
            (
                "/issues/7/comments",
                r#"[{"id":1,"user":{"login":"grace"},"body":"Looks good","created_at":"2026-11-11T10:00:00Z"}]"#
                    .to_owned(),
            ),
            (
                "/issues/7/events",
                r#"[{"event":"labeled","actor":{"login":"ada"},"created_at":"2026-11-11T09:00:00Z","label":{"name":"ui"}},
                    {"event":"subscribed","actor":{"login":"ada"},"created_at":"2026-11-11T09:30:00Z"},
                    {"event":"review_requested","actor":{"login":"ada"},"created_at":"2026-11-11T11:00:00Z","requested_reviewer":{"login":"grace"}}]"#
                    .to_owned(),
            ),
            ("/pulls/7/reviews", "[]".to_owned()),
        ]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: Arc::new(client),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |view, cx| view.select(7, cx));
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            let Some(crate::hosted::Conversation::Loaded(comments)) = view.conversation(7) else {
                panic!("the comments load");
            };
            let events = view.events(7);
            let order: Vec<String> = crate::hosted::timeline_order(comments, events)
                .into_iter()
                .map(|entry| match entry {
                    crate::hosted::EntryAt::Comment(i) => {
                        let c = &comments[i];
                        format!("{}: {}", c.author.username, c.body)
                    }
                    crate::hosted::EntryAt::Event(i) => {
                        let e = &events[i];
                        format!("{} {}", e.actor, e.describe())
                    }
                    crate::hosted::EntryAt::Thread(_) => unreachable!("none were given"),
                })
                .collect();
            assert_eq!(
                order,
                vec![
                    "ada added the ui label",
                    "grace: Looks good",
                    "ada requested a review from grace",
                ]
            );
        });
    }

    #[gpui_kit::test]
    fn keeps_an_unsent_comment_with_its_pull_request(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let client = Canned(vec![
            (
                "/pulls?",
                format!(
                    "[{},{}]",
                    pull(7, "feature/sync", "ada/engine", false),
                    pull(8, "feature/bar", "ada/engine", false)
                ),
            ),
            ("/comments", "[]".to_owned()),
        ]);
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: Arc::new(client),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |view, cx| view.select(7, cx));
        cx.run_until_parked();
        let composer = view
            .read_with(cx, |view, _| view.composer().cloned())
            .expect("the comment box is shown");
        composer.update_in(cx, |input, window, cx| {
            input.set_value("Half a thought", window, cx);
        });
        view.update(cx, |view, cx| view.select(8, cx));
        cx.run_until_parked();
        assert_eq!(
            composer.read_with(cx, |input, _| input.value().to_string()),
            "",
            "the other pull request starts empty"
        );
        assert!(view.read_with(cx, |view, _| view.has_unsent(7)));
        view.update(cx, |view, cx| view.select(7, cx));
        cx.run_until_parked();
        assert_eq!(
            composer.read_with(cx, |input, _| input.value().to_string()),
            "Half a thought"
        );
        assert!(!view.read_with(cx, |view, _| view.has_unsent(7)));
        // GitHub has no API to attach files with.
        assert!(!view.read_with(cx, |view, _| view.can_attach()));
    }

    /// A GitLab account for `ada`.
    fn ada_on_gitlab(root: &std::path::Path, store: &Arc<dyn TokenStore>) {
        let mut accounts = Accounts::load(accounts_path(root), store.clone());
        accounts
            .add(
                Connected {
                    account: Account {
                        kind: ProviderKind::GitLab,
                        host: "gitlab.com".into(),
                        api_url: "https://gitlab.com/api/v4".into(),
                        username: "ada".into(),
                        display_name: None,
                        avatar_url: None,
                    },
                    method: SignInMethod::Token,
                },
                &Secret::new("t"),
            )
            .unwrap();
    }

    /// Answers like [`Canned`], and fails uploads while `refuse` is set.
    struct Uploads {
        canned: Canned,
        refuse: std::sync::atomic::AtomicBool,
        sent: std::sync::Mutex<Vec<Request>>,
    }

    impl HttpClient for Uploads {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
            self.sent.lock().unwrap().push(request.clone());
            if request.url.ends_with("/uploads")
                && self.refuse.load(std::sync::atomic::Ordering::SeqCst)
            {
                return Box::pin(async {
                    Ok(Response {
                        status: 403,
                        headers: Vec::new(),
                        body: br#"{"message":"403 Forbidden"}"#.to_vec(),
                    })
                });
            }
            self.canned.send(request)
        }
    }

    #[gpui_kit::test]
    fn attaches_files_to_comments_and_new_issues(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://gitlab.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada_on_gitlab(&root, &store);
        let merge_request = r#"[{"iid":4,"title":"Crash on start","description":null,"author":{"username":"ada","name":"Ada Lovelace","avatar_url":null},
   "state":"opened","draft":false,"source_branch":"b","target_branch":"main","source_project_id":1,"target_project_id":1,
   "labels":[],"user_notes_count":0,"created_at":"2026-11-01T09:00:00Z","updated_at":"2026-11-02T09:00:00Z",
   "web_url":"https://gitlab.com/ada/engine/-/merge_requests/4"}]"#;
        let client = Arc::new(Uploads {
            canned: Canned(vec![
                ("/merge_requests?", merge_request.to_owned()),
                ("/notes", "[]".to_owned()),
                (
                    "/uploads",
                    r#"{"id":5,"url":"/uploads/66db/shot.png","markdown":"![shot](/uploads/66db/shot.png)"}"#
                        .to_owned(),
                ),
            ]),
            refuse: std::sync::atomic::AtomicBool::new(false),
            sent: std::sync::Mutex::new(Vec::new()),
        });
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |view, cx| view.select(4, cx));
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.can_attach()));
        let composer = view
            .read_with(cx, |view, _| view.composer().cloned())
            .expect("the comment box is shown");
        composer.update_in(cx, |input, window, cx| {
            input.set_value("Look: ", window, cx);
            input.set_selected_range(6..6, cx);
        });
        let shot = root.join("shot.png");
        std::fs::write(&shot, b"\x89PNG\r\n\x1a\n").unwrap();
        view.update_in(cx, |view, window, cx| {
            view.attach_files(vec![shot.clone()], window, cx);
        });
        // The placeholder holds the file's place while it uploads.
        assert_eq!(
            composer.read_with(cx, |input, _| input.value().to_string()),
            "Look: [Uploading shot.png…]()"
        );
        assert_eq!(view.read_with(cx, |view, _| view.attaching(4)), 1);
        cx.run_until_parked();
        assert_eq!(
            composer.read_with(cx, |input, _| input.value().to_string()),
            "Look: ![shot](/uploads/66db/shot.png)"
        );
        assert_eq!(view.read_with(cx, |view, _| view.attaching(4)), 0);
        let upload = client
            .sent
            .lock()
            .unwrap()
            .iter()
            .find(|r| r.url.ends_with("/uploads"))
            .cloned()
            .expect("the file is uploaded");
        assert_eq!(
            upload.url,
            "https://gitlab.com/api/v4/projects/ada%2Fengine/uploads"
        );

        // A refused upload takes its placeholder out and says why.
        client
            .refuse
            .store(true, std::sync::atomic::Ordering::SeqCst);
        view.update_in(cx, |view, window, cx| {
            view.attach_files(vec![shot.clone()], window, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            composer.read_with(cx, |input, _| input.value().to_string()),
            "Look: ![shot](/uploads/66db/shot.png)"
        );
        let error = view.read_with(cx, |view, _| view.action_error(4).map(str::to_owned));
        assert!(
            error.is_some_and(|e| e.contains("Couldn't attach shot.png")),
            "the failure is named"
        );

        // A file over GitLab's limit isn't sent.
        let big = root.join("big.mov");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(101 * 1024 * 1024)
            .unwrap();
        let uploads = client.sent.lock().unwrap().len();
        view.update_in(cx, |view, window, cx| {
            view.attach_files(vec![big], window, cx);
        });
        cx.run_until_parked();
        assert_eq!(client.sent.lock().unwrap().len(), uploads);
        let error = view.read_with(cx, |view, _| view.action_error(4).map(str::to_owned));
        assert!(error.is_some_and(|e| e.contains("big.mov is")));

        // New Issue takes files before the issue exists.
        client
            .refuse
            .store(false, std::sync::atomic::Ordering::SeqCst);
        cx.dispatch_action(commands::NewIssue);
        cx.run_until_parked();
        let sheet = workspace
            .read_with(cx, |w, _| w.new_issue_sheet().cloned())
            .expect("the sheet opens");
        assert!(sheet.read_with(cx, |sheet, _| sheet.can_attach()));
        sheet.update_in(cx, |sheet, window, cx| {
            sheet.attach_files(vec![shot.clone()], window, cx);
        });
        assert_eq!(sheet.read_with(cx, |sheet, _| sheet.uploading()), 1);
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, cx| {
            assert_eq!(sheet.body(cx), "![shot](/uploads/66db/shot.png)");
            assert_eq!(sheet.uploading(), 0);
        });
    }

    #[gpui_kit::test]
    fn closes_issues_as_not_planned(cx: &mut TestAppContext) {
        use bonsai_providers::Method;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let issue = |number: u64, state: &str, reason: &str| {
            format!(
                r#"{{"number":{number},"title":"Issue {number}","body":null,"user":{{"login":"linus"}},"state":"{state}","state_reason":{reason},"labels":[],"comments":0,"created_at":"2026-11-10T09:00:00Z","updated_at":"2026-11-12T09:00:00Z","html_url":"https://github.com/ada/engine/issues/{number}"}}"#
            )
        };
        let client = Arc::new(Routes {
            routes: vec![
                (
                    Method::Get,
                    "/repos/ada/engine/issues?",
                    format!(
                        "[{},{}]",
                        issue(4, "open", "null"),
                        issue(3, "closed", r#""not_planned""#)
                    ),
                ),
                (Method::Patch, "/issues/4", "{}".into()),
            ],
            sent: std::sync::Mutex::new(Vec::new()),
        });
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowIssues);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |view, cx| {
            view.set_filter(bonsai_providers::StateFilter::All, cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            let three = view.items().iter().find(|i| i.number == 3).unwrap();
            assert!(three.not_planned, "GitHub's state reason is read");
        });
        view.update(cx, |view, cx| {
            view.select(4, cx);
            view.close_not_planned(cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            let four = view.selected().unwrap();
            assert_eq!(four.state, ItemState::Closed);
            assert!(four.not_planned);
        });
        let sent = client.sent.lock().unwrap().clone();
        assert_eq!(
            sent[0].1,
            serde_json::json!({ "state": "closed", "state_reason": "not_planned" })
        );
    }

    /// GitHub that lists no pull requests and records the one created.
    struct Creates(std::sync::Mutex<Vec<serde_json::Value>>);

    impl HttpClient for Creates {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
            let body = if request.method == bonsai_providers::Method::Post {
                let sent: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                self.0.lock().unwrap().push(sent.clone());
                format!(
                    r#"{{"number":8,"title":{},"body":"","user":{{"login":"ada"}},"state":"open","draft":{},"merged_at":null,"head":{{"ref":{},"repo":{{"full_name":"ada/engine"}}}},"base":{{"ref":{},"repo":{{"full_name":"ada/engine"}}}},"created_at":"2026-11-16T09:00:00Z","updated_at":"2026-11-16T09:00:00Z","html_url":"https://github.com/ada/engine/pull/8"}}"#,
                    sent["title"], sent["draft"], sent["head"], sent["base"]
                )
            } else {
                "[]".to_owned()
            };
            Box::pin(async move {
                Ok(Response {
                    status: if request.method == bonsai_providers::Method::Post {
                        201
                    } else {
                        200
                    },
                    headers: Vec::new(),
                    body: body.into_bytes(),
                })
            })
        }
    }

    /// GitHub, holding pull request 42 for every commit, and recording
    /// what it was asked.
    struct CommitHost {
        asked: std::sync::Mutex<Vec<String>>,
    }

    impl HttpClient for CommitHost {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
            self.asked.lock().unwrap().push(request.url.clone());
            let body = if request.url.contains("/pulls?per_page=100")
                && request.url.contains("/commits/")
            {
                r#"[{"number":42,"title":"Fix the sync bar","body":"","user":{"login":"ada"},"state":"closed","draft":false,"merged_at":"2026-11-16T09:00:00Z","head":{"ref":"sync","repo":{"full_name":"ada/engine"}},"base":{"ref":"main","repo":{"full_name":"ada/engine"}},"created_at":"2026-11-16T09:00:00Z","updated_at":"2026-11-16T09:00:00Z","html_url":"https://github.com/ada/engine/pull/42"}]"#
            } else {
                "[]"
            };
            Box::pin(async move {
                Ok(Response {
                    status: 200,
                    headers: Vec::new(),
                    body: body.as_bytes().to_vec(),
                })
            })
        }
    }

    #[gpui_kit::test]
    fn history_shows_the_pull_requests_that_hold_a_commit(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &["commit", "-q", "--allow-empty", "-m", "Fix the sync bar"],
        );
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let first = git(&local, &["rev-parse", "HEAD~1"]).trim().to_owned();
        let second = git(&local, &["rev-parse", "HEAD"]).trim().to_owned();
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let client = Arc::new(CommitHost {
            asked: std::sync::Mutex::new(Vec::new()),
        });
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
            workspace.set_section(Section::History, cx);
        });
        cx.run_until_parked();
        let history = workspace.read_with(cx, |w, _| w.history_view().unwrap());
        let pulls = workspace.read_with(cx, |w, _| w.tabs[w.active].commit_pulls.clone());
        // Passing over a commit doesn't ask about it; the one the
        // selection stops at is asked about once.
        for sha in [&first, &second] {
            history.update(cx, |history, cx| {
                history.reveal(&bonsai_git::Oid::new(sha.clone()), cx);
            });
            cx.run_until_parked();
        }
        let asked = |client: &CommitHost| {
            client
                .asked
                .lock()
                .unwrap()
                .iter()
                .filter(|url| url.contains("/commits/") && url.contains("/pulls"))
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(asked(&client), Vec::<String>::new());
        cx.executor()
            .advance_clock(crate::commit_pulls::SETTLE + std::time::Duration::from_millis(50));
        cx.run_until_parked();
        assert_eq!(
            asked(&client),
            [format!(
                "https://api.github.com/repos/ada/engine/commits/{second}/pulls?per_page=100"
            )]
        );
        pulls.read_with(cx, |pulls, _| {
            let found = pulls.pulls(&second);
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].number, 42);
            assert_eq!(found[0].state, ItemState::Merged);
            assert!(pulls.get(&first).is_none());
        });
        // Coming back to it reads what was found.
        history.update(cx, |history, cx| {
            history.reveal(&bonsai_git::Oid::new(first.clone()), cx);
        });
        cx.run_until_parked();
        history.update(cx, |history, cx| {
            history.reveal(&bonsai_git::Oid::new(second.clone()), cx);
        });
        cx.executor()
            .advance_clock(crate::commit_pulls::SETTLE + std::time::Duration::from_millis(50));
        cx.run_until_parked();
        assert_eq!(asked(&client).len(), 1);

        // Clicking it shows it in Pull Requests.
        history.update(cx, |_, cx| {
            cx.emit(crate::history::HistoryEvent::ShowPullRequest(42));
        });
        cx.run_until_parked();
        workspace.read_with(cx, |w, cx| {
            assert_eq!(w.section(), Section::PullRequests);
            let list = w.hosted_view().unwrap();
            assert_eq!(list.read(cx).selected_number(), Some(42));
        });
    }

    #[gpui_kit::test]
    fn opens_a_pull_request_from_a_commit_in_history(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let upstream = root.join("upstream.git");
        std::fs::create_dir(&upstream).unwrap();
        git(&upstream, &["init", "-q", "--bare", "-b", "main"]);
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        let hosted = "https://github.com/ada/engine.git";
        git(&local, &["remote", "add", "origin", hosted]);
        git(
            &local,
            &[
                "config",
                &format!("url.{}.insteadOf", upstream.display()),
                hosted,
            ],
        );
        git(&local, &["push", "-q", "-u", "origin", "main"]);
        git(
            &local,
            &[
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "Fix the sync bar (#12)",
            ],
        );
        git(
            &local,
            &["commit", "-q", "--allow-empty", "-m", "Something after it"],
        );
        let commit = git(&local, &["rev-parse", "HEAD~1"]).trim().to_owned();
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let client = Arc::new(Creates(std::sync::Mutex::new(Vec::new())));
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        let refs = workspace.read_with(cx, |w, _| w.tabs[w.active].refs.clone());
        refs.update(cx, |refs, cx| {
            refs.show(
                crate::refs::RefDialog::PullFromHere {
                    start: commit.clone(),
                    summary: "Fix the sync bar (#12)".to_owned(),
                },
                cx,
            );
        });
        cx.run_until_parked();
        refs.update_in(cx, crate::refs::RefsPanel::confirm);
        cx.run_until_parked();
        // The branch is made at the commit, without switching to it, and
        // pushed with its upstream as New Pull Request opens for it.
        assert_eq!(
            git(&local, &["rev-parse", "fix-the-sync-bar-12"]).trim(),
            commit
        );
        assert_eq!(git(&local, &["branch", "--show-current"]).trim(), "main");
        assert_eq!(
            git(
                &local,
                &[
                    "rev-parse",
                    "--abbrev-ref",
                    "fix-the-sync-bar-12@{upstream}"
                ]
            )
            .trim(),
            "origin/fix-the-sync-bar-12"
        );
        let sheet = workspace
            .read_with(cx, |w, _| w.create_pull_sheet().cloned())
            .expect("the sheet opens");
        sheet.update(cx, |sheet, cx| {
            assert_eq!(*sheet.phase(), CreatePhase::Form);
            assert!(sheet.can_submit(cx));
            sheet.submit(cx);
        });
        cx.run_until_parked();
        let sent = client.0.lock().unwrap()[0].clone();
        assert_eq!(sent["head"], "fix-the-sync-bar-12");
        assert_eq!(sent["base"], "main");
        assert_eq!(sent["title"], "Fix the sync bar (#12)");
    }

    #[gpui_kit::test]
    fn pushes_the_branch_and_opens_a_pull_request(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let upstream = root.join("upstream.git");
        std::fs::create_dir(&upstream).unwrap();
        git(&upstream, &["init", "-q", "--bare", "-b", "main"]);
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        let hosted = "https://github.com/ada/engine.git";
        git(&local, &["remote", "add", "origin", hosted]);
        git(
            &local,
            &[
                "config",
                &format!("url.{}.insteadOf", upstream.display()),
                hosted,
            ],
        );
        git(&local, &["push", "-q", "-u", "origin", "main"]);
        git(&local, &["switch", "-q", "-c", "feature/empty-repo-fix"]);
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Fix it"]);

        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        let mut accounts = Accounts::load(accounts_path(&root), store.clone());
        accounts
            .add(
                Connected {
                    account: Account {
                        kind: ProviderKind::GitHub,
                        host: "github.com".into(),
                        api_url: "https://api.github.com".into(),
                        username: "ada".into(),
                        display_name: None,
                        avatar_url: None,
                    },
                    method: SignInMethod::Token,
                },
                &Secret::new("t"),
            )
            .unwrap();
        let client = Arc::new(Creates(std::sync::Mutex::new(Vec::new())));
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::CreatePullRequest);
        cx.run_until_parked();
        let sheet = workspace
            .read_with(cx, |w, _| w.create_pull_sheet().cloned())
            .expect("the sheet opens");
        sheet.update(cx, |sheet, cx| {
            assert!(sheet.can_submit(cx));
            sheet.set_draft(true, cx);
            sheet.submit(cx);
        });
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, _| {
            assert_eq!(sheet.error(), None);
            assert!(matches!(sheet.phase(), CreatePhase::Done(pull) if pull.number == 8));
        });
        let sent = client.0.lock().unwrap()[0].clone();
        assert_eq!(sent["head"], "feature/empty-repo-fix");
        assert_eq!(sent["base"], "main");
        assert_eq!(sent["title"], "Empty repo fix");
        assert_eq!(sent["draft"], true);
        // Pushed first, with its upstream set.
        assert_eq!(
            git(&local, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
            "origin/feature/empty-repo-fix"
        );
        let list = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        list.read_with(cx, |list, _| {
            assert_eq!(list.target().unwrap().remote, "origin");
        });
    }

    #[gpui_kit::test]
    fn opens_a_pull_request_from_the_accounts_fork(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        for (remote, owner) in [("origin", "grace"), ("ada", "ada")] {
            let bare = root.join(format!("{owner}.git"));
            std::fs::create_dir(&bare).unwrap();
            git(&bare, &["init", "-q", "--bare", "-b", "main"]);
            let hosted = format!("https://github.com/{owner}/engine.git");
            git(&local, &["remote", "add", remote, &hosted]);
            git(
                &local,
                &[
                    "config",
                    &format!("url.{}.insteadOf", bare.display()),
                    &hosted,
                ],
            );
            git(&local, &["push", "-q", remote, "main"]);
        }
        git(&local, &["branch", "-q", "-u", "origin/main", "main"]);
        git(&local, &["switch", "-q", "-c", "fix-typo"]);
        git(
            &local,
            &["commit", "-q", "--allow-empty", "-m", "Fix a typo"],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let client = Arc::new(Creates(std::sync::Mutex::new(Vec::new())));
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::CreatePullRequest);
        cx.run_until_parked();
        let sheet = workspace
            .read_with(cx, |w, _| w.create_pull_sheet().cloned())
            .expect("the sheet opens");
        sheet.update(cx, crate::create_pull_sheet::CreatePullSheet::submit);
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, _| assert_eq!(sheet.error(), None));
        let sent = client.0.lock().unwrap()[0].clone();
        // Opened on the repository, from the branch in the fork.
        assert_eq!(sent["head"], "ada:fix-typo");
        assert_eq!(
            git(&local, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
            "ada/fix-typo"
        );
    }

    /// Answers by method and URL substring, and records what it was sent.
    struct Routes {
        routes: Vec<(bonsai_providers::Method, &'static str, String)>,
        sent: std::sync::Mutex<Vec<(String, serde_json::Value)>>,
    }

    impl HttpClient for Routes {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
            if !request.body.is_empty() {
                self.sent.lock().unwrap().push((
                    request.url.clone(),
                    serde_json::from_slice(&request.body).unwrap(),
                ));
            }
            let body = self
                .routes
                .iter()
                .find(|(method, key, _)| *method == request.method && request.url.contains(key))
                .map(|(_, _, body)| body.clone());
            Box::pin(async move {
                body.map(|body| Response {
                    status: 200,
                    headers: Vec::new(),
                    body: body.into_bytes(),
                })
                .ok_or_else(|| format!("unexpected request: {}", request.url))
            })
        }
    }

    fn ada(root: &std::path::Path, store: &Arc<dyn TokenStore>) {
        let mut accounts = Accounts::load(accounts_path(root), store.clone());
        accounts
            .add(
                Connected {
                    account: Account {
                        kind: ProviderKind::GitHub,
                        host: "github.com".into(),
                        api_url: "https://api.github.com".into(),
                        username: "ada".into(),
                        display_name: None,
                        avatar_url: None,
                    },
                    method: SignInMethod::Token,
                },
                &Secret::new("t"),
            )
            .unwrap();
    }

    /// GitHub's answers for New Pull Request's pickers and what follows
    /// creating one; asking for reviewers fails until `reviews_work`.
    struct Picks {
        sent: std::sync::Mutex<Vec<(bonsai_providers::Method, String, serde_json::Value)>>,
        reviews_work: std::sync::atomic::AtomicBool,
    }

    impl HttpClient for Picks {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
            use bonsai_providers::Method;
            let url = request.url.clone();
            if !request.body.is_empty() {
                self.sent.lock().unwrap().push((
                    request.method,
                    url.clone(),
                    serde_json::from_slice(&request.body).unwrap(),
                ));
            }
            let (status, body) = match request.method {
                Method::Get if url.contains("/assignees") => (
                    200,
                    r#"[{"login":"ada"},{"login":"linus"},{"login":"grace","name":"Grace Hopper"}]"#
                        .to_owned(),
                ),
                Method::Get if url.contains("/labels") => (
                    200,
                    r#"[{"name":"bug","color":"d73a4a"},{"name":"ui","color":"1d76db"}]"#
                        .to_owned(),
                ),
                Method::Get if url.contains("/milestones") => (
                    200,
                    r#"[{"number":3,"title":"1.0","due_on":"2026-12-20T08:00:00Z"}]"#.to_owned(),
                ),
                Method::Get => (200, "[]".to_owned()),
                Method::Post if url.contains("/requested_reviewers") => {
                    if self.reviews_work.load(std::sync::atomic::Ordering::SeqCst) {
                        (201, "{}".to_owned())
                    } else {
                        (
                            422,
                            r#"{"message":"Reviews may only be requested from collaborators."}"#
                                .to_owned(),
                        )
                    }
                }
                Method::Post if url.ends_with("/pulls") => (
                    201,
                    r#"{"number":8,"title":"Calendar","body":"","user":{"login":"ada"},"state":"open","draft":false,"merged_at":null,"head":{"ref":"calendar","repo":{"full_name":"ada/engine"}},"base":{"ref":"main","repo":{"full_name":"ada/engine"}},"created_at":"2026-11-16T09:00:00Z","updated_at":"2026-11-16T09:00:00Z","html_url":"https://github.com/ada/engine/pull/8"}"#
                        .to_owned(),
                ),
                Method::Patch if url.contains("/issues/8") => (200, "{}".to_owned()),
                _ => return Box::pin(async move { Err(format!("unexpected request: {url}")) }),
            };
            Box::pin(async move {
                Ok(Response {
                    status,
                    headers: Vec::new(),
                    body: body.into_bytes(),
                })
            })
        }
    }

    #[gpui_kit::test]
    fn sets_reviewers_assignees_labels_and_a_milestone_on_a_new_pull_request(
        cx: &mut TestAppContext,
    ) {
        use crate::create_pull_sheet::{CreatePullSheet, Extra};
        use bonsai_providers::{Method, Milestone};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let upstream = root.join("upstream.git");
        std::fs::create_dir(&upstream).unwrap();
        git(&upstream, &["init", "-q", "--bare", "-b", "main"]);
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        std::fs::create_dir_all(local.join(".github")).unwrap();
        std::fs::write(
            local.join(".github/CODEOWNERS"),
            "* @linus\n/src/ @grace @ada @org/backend\n",
        )
        .unwrap();
        git(&local, &["add", "."]);
        git(&local, &["commit", "-q", "-m", "Start"]);
        let hosted = "https://github.com/ada/engine.git";
        git(&local, &["remote", "add", "origin", hosted]);
        git(
            &local,
            &[
                "config",
                &format!("url.{}.insteadOf", upstream.display()),
                hosted,
            ],
        );
        git(&local, &["push", "-q", "-u", "origin", "main"]);
        git(&local, &["switch", "-q", "-c", "calendar"]);
        std::fs::create_dir_all(local.join("src")).unwrap();
        std::fs::write(local.join("src/calendar.rs"), "fn main() {}\n").unwrap();
        git(&local, &["add", "."]);
        git(&local, &["commit", "-q", "-m", "Add a calendar"]);

        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let client = Arc::new(Picks {
            sent: std::sync::Mutex::new(Vec::new()),
            reviews_work: std::sync::atomic::AtomicBool::new(false),
        });
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::CreatePullRequest);
        cx.run_until_parked();
        let sheet = workspace
            .read_with(cx, |w, _| w.create_pull_sheet().cloned())
            .expect("the sheet opens");
        sheet.read_with(cx, |sheet, _| {
            let pickers = sheet.pickers();
            assert!(pickers.reviewers && pickers.assignees && pickers.labels && pickers.milestone);
            // The code owner of src/, not the account itself or a team.
            assert_eq!(sheet.code_owners(), ["grace"]);
        });
        // Picking from the menu leaves it open for the next pick.
        let menu = sheet.read_with(cx, |sheet, _| sheet.reviewers_menu().clone());
        menu.update_in(cx, crate::ui::menu::MenuState::open);
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(menu.read_with(cx, |menu, _| menu.is_open()));
        sheet.update(cx, |sheet, cx| {
            assert_eq!(sheet.extras().reviewers, ["grace"]);
            sheet.toggle_reviewer("linus", cx);
            sheet.toggle_reviewer("linus", cx);
            sheet.toggle_assignee("ada", cx);
            sheet.toggle_label("bug", cx);
            sheet.set_milestone(
                Some(Milestone {
                    id: 3,
                    title: "1.0".into(),
                    due_on: Some("2026-12-20".into()),
                }),
                cx,
            );
            sheet.submit(cx);
        });
        cx.run_until_parked();
        let sent = client.sent.lock().unwrap().clone();
        let after: Vec<(Method, String, serde_json::Value)> = sent
            .into_iter()
            .skip_while(|(_, url, _)| !url.ends_with("/pulls"))
            // The pull request shows behind the sheet as soon as it's
            // open, and the host is asked about its merge.
            .filter(|(_, url, _)| !url.ends_with("/graphql"))
            .map(|(method, url, body)| {
                let path = url.split("/repos/ada/engine").nth(1).unwrap().to_owned();
                (method, path, body)
            })
            .collect();
        assert_eq!(
            after,
            [
                (
                    Method::Post,
                    "/pulls".to_owned(),
                    serde_json::json!({"title": "Calendar", "body": "", "head": "calendar", "base": "main", "draft": false})
                ),
                (
                    Method::Post,
                    "/pulls/8/requested_reviewers".to_owned(),
                    serde_json::json!({"reviewers": ["grace"]})
                ),
                (
                    Method::Patch,
                    "/issues/8".to_owned(),
                    serde_json::json!({"assignees": ["ada"]})
                ),
                (
                    Method::Patch,
                    "/issues/8".to_owned(),
                    serde_json::json!({"labels": ["bug"]})
                ),
                (
                    Method::Patch,
                    "/issues/8".to_owned(),
                    serde_json::json!({"milestone": 3})
                ),
            ]
        );
        // It opened; the reviewers that didn't apply are said, and retried.
        sheet.read_with(cx, |sheet, _| {
            assert!(matches!(sheet.phase(), CreatePhase::Done(pull) if pull.number == 8));
            let unapplied: Vec<Extra> = sheet.unapplied().iter().map(|(part, _)| *part).collect();
            assert_eq!(unapplied, [Extra::Reviewers]);
        });
        client
            .reviews_work
            .store(true, std::sync::atomic::Ordering::SeqCst);
        client.sent.lock().unwrap().clear();
        sheet.update(cx, CreatePullSheet::retry_extras);
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, _| assert_eq!(sheet.unapplied(), []));
        let retried: Vec<String> = client
            .sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, url, _)| !url.ends_with("/graphql"))
            .map(|(_, url, body)| format!("{url} {body}"))
            .collect();
        assert_eq!(
            retried,
            [
                "https://api.github.com/repos/ada/engine/pulls/8/requested_reviewers {\"reviewers\":[\"grace\"]}"
            ]
        );
    }

    #[gpui_kit::test]
    fn previews_a_pull_requests_merge_and_updates_its_branch(cx: &mut TestAppContext) {
        use bonsai_providers::Method;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        // origin/main and origin/feature/sync both change the same line.
        std::fs::write(local.join("sync.rs"), "one\n").unwrap();
        git(&local, &["add", "--all"]);
        git(&local, &["commit", "-q", "-m", "Start"]);
        git(&local, &["switch", "-q", "-c", "feature/sync"]);
        std::fs::write(local.join("sync.rs"), "feature\n").unwrap();
        git(&local, &["commit", "-q", "-am", "Sync"]);
        git(&local, &["switch", "-q", "main"]);
        std::fs::write(local.join("sync.rs"), "main\n").unwrap();
        git(&local, &["commit", "-q", "-am", "Main"]);
        git(&local, &["commit", "-q", "--allow-empty", "-m", "More"]);
        git(&local, &["update-ref", "refs/remotes/origin/main", "main"]);
        git(
            &local,
            &[
                "update-ref",
                "refs/remotes/origin/feature/sync",
                "feature/sync",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let client = Arc::new(Routes {
            routes: vec![
                (
                    Method::Get,
                    "/pulls?",
                    format!("[{}]", pull(7, "feature/sync", "ada/engine", false)),
                ),
                (Method::Get, "/issues/7/comments", "[]".into()),
                (
                    Method::Put,
                    "/pulls/7/update-branch",
                    r#"{"message":"Updating pull request branch."}"#.into(),
                ),
                (
                    Method::Post,
                    "/graphql",
                    r#"{"data":{"repository":{"pullRequest":{"id":"PR_7"}},"enablePullRequestAutoMerge":{}}}"#.into(),
                ),
            ],
            sent: std::sync::Mutex::new(Vec::new()),
        });
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |view, cx| {
            view.select(7, cx);
            view.load_conversation(cx);
        });
        cx.run_until_parked();
        // The pull request's head commit isn't here, so its branch's last
        // fetched commit stands in.
        view.read_with(cx, |view, _| {
            let preview = view.merge_preview().expect("the merge is previewed");
            assert_eq!(preview.conflicts, ["sync.rs"]);
            assert_eq!(preview.behind, 2);
        });

        view.update(cx, HostedView::update_branch);
        cx.run_until_parked();
        let sent = client.sent.lock().unwrap().clone();
        assert!(
            sent.iter()
                .any(|(url, _)| url.ends_with("/pulls/7/update-branch")),
            "{sent:?}"
        );

        // The host merges it once its checks pass.
        view.update(cx, |view, cx| {
            view.set_merge_method(bonsai_providers::MergeMethod::Rebase, cx);
            view.set_auto_merge(true, cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert!(view.selected().unwrap().pull.as_ref().unwrap().auto_merge);
        });
        let sent = client.sent.lock().unwrap().clone();
        let (_, enable) = sent.last().unwrap();
        assert!(
            enable["query"]
                .as_str()
                .unwrap()
                .contains("enablePullRequestAutoMerge")
        );
        assert_eq!(enable["variables"]["method"], "REBASE");
    }

    #[gpui_kit::test]
    fn reads_the_conversation_merges_and_opens_issues(cx: &mut TestAppContext) {
        use bonsai_providers::Method;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let client = Arc::new(Routes {
            routes: vec![
                (Method::Get, "/pulls?", format!("[{}]", pull(7, "feature/sync", "ada/engine", false))),
                (
                    Method::Get,
                    "/issues/7/comments",
                    r#"[{"user":{"login":"grace","type":"User"},"body":"Ship it","created_at":"2026-11-12T09:00:00Z"}]"#.into(),
                ),
                (Method::Get, "/pulls/7/reviews", "[]".into()),
                (Method::Put, "/pulls/7/merge", r#"{"merged":true}"#.into()),
                (Method::Get, "/issues?", "[]".into()),
                (
                    Method::Post,
                    "/repos/ada/engine/issues",
                    r#"{"number":10,"title":"Crash","body":"","user":{"login":"ada"},"state":"open","labels":[],"comments":0,"created_at":"2026-11-16T09:00:00Z","updated_at":"2026-11-16T09:00:00Z","html_url":"https://github.com/ada/engine/issues/10"}"#.into(),
                ),
            ],
            sent: std::sync::Mutex::new(Vec::new()),
        });
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, HostedView::load_conversation);
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            let Some(crate::hosted::Conversation::Loaded(comments)) = view.conversation(7) else {
                panic!("comments load");
            };
            assert_eq!(comments[0].body, "Ship it");
        });

        view.update(cx, |view, cx| {
            view.set_merge_method(bonsai_providers::MergeMethod::Squash, cx);
            view.merge(cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.selected().unwrap().state, ItemState::Merged);
        });
        // Asking why it can't merge yet goes first.
        let merged = client
            .sent
            .lock()
            .unwrap()
            .iter()
            .find(|(url, _)| url.ends_with("/pulls/7/merge"))
            .cloned()
            .expect("the merge is sent");
        assert_eq!(merged.1["merge_method"], "squash");

        // The repository's issue template fills in the description.
        std::fs::create_dir_all(local.join(".github/ISSUE_TEMPLATE")).unwrap();
        std::fs::write(
            local.join(".github/ISSUE_TEMPLATE/bug.md"),
            "---\nname: Bug\n---\nWhat happened?\n",
        )
        .unwrap();
        cx.dispatch_action(commands::NewIssue);
        cx.run_until_parked();
        let sheet = workspace
            .read_with(cx, |w, _| w.new_issue_sheet().cloned())
            .expect("the sheet opens");
        sheet.read_with(cx, |sheet, cx| assert_eq!(sheet.body(cx), "What happened?"));
        let title = sheet.read_with(cx, |sheet, _| sheet.title_input().clone());
        title.update_in(cx, |input, window, cx| input.set_value("Crash", window, cx));
        sheet.update(cx, crate::new_issue_sheet::NewIssueSheet::submit);
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, _| {
            assert_eq!(sheet.error(), None);
            assert!(matches!(
                sheet.phase(),
                crate::new_issue_sheet::Phase::Done(issue) if issue.number == 10
            ));
        });
        let created = client.sent.lock().unwrap().last().unwrap().1.clone();
        assert_eq!(created["title"], "Crash");
        assert_eq!(created["body"], "What happened?");
    }

    #[gpui_kit::test]
    fn merges_with_a_message_deletes_the_branch_and_cleans_up(cx: &mut TestAppContext) {
        use bonsai_providers::Method;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "--allow-empty", "-m", "Start"]);
        git(&local, &["switch", "-c", "feature/sync"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let one = pull(7, "feature/sync", "ada/engine", false);
        let client = Arc::new(Routes {
            routes: vec![
                // No other open pull request uses the branch, and it is
                // still at the commit that merged.
                (Method::Get, "/pulls?state=open&base=", "[]".into()),
                (Method::Get, "/pulls?state=open&head=", "[]".into()),
                (
                    Method::Get,
                    "/git/ref/heads/feature/sync",
                    r#"{"object":{"sha":"abc7"}}"#.into(),
                ),
                (Method::Get, "/pulls?", format!("[{one}]")),
                (Method::Get, "/issues/7/comments", "[]".into()),
                (Method::Get, "/repos/ada/engine/pulls/7", one.clone()),
                (Method::Put, "/pulls/7/merge", r#"{"merged":true}"#.into()),
                (
                    Method::Delete,
                    "/git/refs/heads/feature/sync",
                    String::new(),
                ),
            ],
            sent: std::sync::Mutex::new(Vec::new()),
        });
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |view, cx| {
            view.select(7, cx);
            view.set_merge_method(bonsai_providers::MergeMethod::Squash, cx);
            view.set_delete_branch(true, cx);
        });
        // The message starts as the host would write it.
        view.update_in(cx, HostedView::toggle_merge_message);
        let title = view.read_with(cx, |view, cx| {
            let message = view.merge_message().expect("the editor opens");
            assert_eq!(message.title.read(cx).value(), "Pull 7 (#7)");
            assert_eq!(message.body.read(cx).value(), "About **feature/sync**.");
            message.title.clone()
        });
        title.update_in(cx, |input, window, cx| {
            input.set_value("Sync faster (#7)", window, cx);
        });
        // Once the host has been asked what stands before the merge:
        // until then merging waits, in case the branch has a merge queue.
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        view.update(cx, HostedView::merge);
        cx.run_until_parked();
        let sent = client.sent.lock().unwrap().clone();
        let (_, merged) = sent
            .iter()
            .find(|(url, _)| url.ends_with("/pulls/7/merge"))
            .expect("the merge is sent");
        assert_eq!(merged["merge_method"], "squash");
        assert_eq!(merged["commit_title"], "Sync faster (#7)");
        assert_eq!(merged["commit_message"], "About **feature/sync**.");
        assert_eq!(merged["sha"], "abc7");
        view.read_with(cx, |view, _| {
            assert_eq!(view.selected().unwrap().state, ItemState::Merged);
            assert_eq!(view.action_error(7), None);
            let here = view.merged_here().expect("the branch is checked out here");
            assert_eq!(here.branch, "feature/sync");
            assert_eq!(here.base, "main");
        });

        // Switching away offers the merged branch to Clean Up Branches.
        view.update(cx, HostedView::switch_and_clean_up);
        cx.run_until_parked();
        assert_eq!(git(&local, &["branch", "--show-current"]).trim(), "main");
        workspace.read_with(cx, |workspace, _| {
            assert!(workspace.clean_up_dialog().is_some());
        });
    }

    #[gpui_kit::test]
    fn delete_branch_starts_from_the_repositorys_setting(cx: &mut TestAppContext) {
        use bonsai_providers::Method;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let one = pull(7, "feature/sync", "ada/engine", false);
        let client = Arc::new(Routes {
            routes: vec![
                (Method::Get, "/pulls?", format!("[{one}]")),
                (Method::Get, "/issues/7/comments", "[]".into()),
                (Method::Get, "/repos/ada/engine/pulls/7", one.clone()),
                (
                    Method::Get,
                    "api.github.com/repos/ada/engine",
                    r#"{"full_name":"ada/engine","delete_branch_on_merge":true}"#.into(),
                ),
            ],
            sent: std::sync::Mutex::new(Vec::new()),
        });
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |view, cx| {
            view.select(7, cx);
            view.load_conversation(cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            // Ticked, as GitHub would delete it anyway.
            assert!(view.deletes_branch(7));
            let setting = view.branch_setting(7).unwrap();
            assert_eq!(setting.deletes, Some(true));
            assert!(!setting.keeps_when_asked);
        });
        view.update(cx, |view, cx| view.set_delete_branch(false, cx));
        view.read_with(cx, |view, _| {
            assert!(!view.deletes_branch(7));
            // Another pull request starts from its own setting again.
            assert!(!view.deletes_branch(8));
        });
    }

    #[gpui_kit::test]
    fn moves_a_pull_request_onto_another_base(cx: &mut TestAppContext) {
        use bonsai_providers::Method;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "--allow-empty", "-m", "Start"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        for branch in ["main", "release/1.2", "feature/sync"] {
            git(
                &local,
                &[
                    "update-ref",
                    &format!("refs/remotes/origin/{branch}"),
                    "HEAD",
                ],
            );
        }
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let one = pull(7, "feature/sync", "ada/engine", false);
        let moved = one.replace(r#""base":{"ref":"main""#, r#""base":{"ref":"release/1.2""#);
        let client = Arc::new(Routes {
            routes: vec![
                (Method::Get, "/pulls?", format!("[{one}]")),
                (Method::Get, "/issues/7/comments", "[]".into()),
                (Method::Patch, "/repos/ada/engine/pulls/7", moved.clone()),
                (Method::Get, "/repos/ada/engine/pulls/7", moved),
            ],
            sent: std::sync::Mutex::new(Vec::new()),
        });
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |view, cx| view.select(7, cx));
        cx.run_until_parked();
        // The remote's branches, main first, but its own head.
        view.read_with(cx, |view, cx| {
            assert_eq!(view.base_choices(cx), ["main", "release/1.2"]);
        });
        view.update(cx, |view, cx| view.set_base("release/1.2".into(), cx));
        cx.run_until_parked();
        let sent = client.sent.lock().unwrap().clone();
        let (_, edit) = sent
            .iter()
            .find(|(url, _)| url.ends_with("/pulls/7"))
            .expect("the base is sent");
        assert_eq!(edit, &serde_json::json!({ "base": "release/1.2" }));
        view.read_with(cx, |view, _| {
            assert_eq!(
                view.selected().unwrap().pull.as_ref().unwrap().base,
                "release/1.2"
            );
            assert_eq!(view.action_error(7), None);
        });
    }

    #[gpui_kit::test]
    fn comments_on_closes_and_reopens_pull_requests(cx: &mut TestAppContext) {
        use bonsai_providers::Method;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        // Who owns the changed files shows on each one.
        std::fs::create_dir_all(local.join(".github")).unwrap();
        std::fs::write(
            local.join(".github/CODEOWNERS"),
            "* @ada\nsrc/ @grace @org/sync\n",
        )
        .unwrap();
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let client = Arc::new(Routes {
            routes: vec![
                (Method::Get, "/pulls?", format!("[{}]", pull(7, "feature/sync", "ada/engine", false))),
                (Method::Get, "/issues/7/comments", "[]".into()),
                (
                    Method::Post,
                    "/issues/7/comments",
                    r#"{"user":{"login":"ada","type":"User"},"body":"Looks good","created_at":"2026-11-16T09:00:00Z"}"#.into(),
                ),
                (Method::Patch, "/issues/7", r#"{"number":7}"#.into()),
                (Method::Post, "/pulls/7/reviews", r#"{"id":1}"#.into()),
                (Method::Get, "/pulls/7/reviews", "[]".into()),
                (
                    Method::Post,
                    "/graphql",
                    r#"{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[{"id":"PRRT_5","isResolved":false,"comments":{"nodes":[{"databaseId":5}]}}]}}},"resolveReviewThread":{"thread":{"id":"PRRT_5"}}}}"#.into(),
                ),
                (
                    Method::Post,
                    "/pulls/7/comments/5/replies",
                    r#"{"id":7,"in_reply_to_id":5,"path":"src/sync.rs","line":1,"side":"RIGHT","user":{"login":"ada"},"body":"Because","created_at":"2026-11-16T09:00:00Z"}"#.into(),
                ),
                (
                    Method::Post,
                    "/pulls/7/comments",
                    r#"{"id":6,"path":"src/sync.rs","line":2,"side":"RIGHT","user":{"login":"ada"},"body":"Nice","created_at":"2026-11-16T09:00:00Z"}"#.into(),
                ),
                (
                    Method::Get,
                    "/pulls/7/comments",
                    r#"[{"id":5,"path":"src/sync.rs","line":1,"side":"RIGHT","user":{"login":"grace"},"body":"Why?","created_at":"2026-11-12T09:00:00Z"}]"#.into(),
                ),
                (
                    Method::Get,
                    "/pulls/7/files",
                    r#"[{"filename":"src/sync.rs","status":"modified","additions":2,"deletions":1,"patch":"@@ -1,2 +1,3 @@\n-old\n+new\n+more"}]"#.into(),
                ),
                (
                    Method::Get,
                    "/commits/abc7/check-runs",
                    r#"{"check_runs":[{"name":"core","status":"completed","conclusion":"success","html_url":null},{"name":"macos","status":"in_progress","conclusion":null,"html_url":null}]}"#.into(),
                ),
                // The commit's statuses, which are checks too: none.
                (
                    Method::Get,
                    "/status?",
                    r#"{"state":"success","statuses":[]}"#.into(),
                ),
            ],
            sent: std::sync::Mutex::new(Vec::new()),
        });
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, HostedView::load_conversation);
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            let Some(crate::hosted::Checks::Loaded(checks)) = view.checks(7) else {
                panic!("checks load");
            };
            assert_eq!(checks.len(), 2);
            assert_eq!(checks[1].state, bonsai_providers::CheckState::Pending);
        });
        view.update(cx, |view, cx| view.show_files(true, cx));
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            let Some(crate::hosted::Files::Loaded(files)) = view.files(7) else {
                panic!("files load");
            };
            assert_eq!(files[0].path, "src/sync.rs");
            assert_eq!(files[0].additions, 2);
            assert_eq!(
                view.file_owners("src/sync.rs").as_deref(),
                Some("@grace @org/sync")
            );
            assert_eq!(view.file_owners("README.md").as_deref(), Some("@ada"));
            assert_eq!(view.line_comments(7)[0].comment.body, "Why?");
        });
        // Marking a file viewed folds it until its diff changes.
        let file = view.read_with(cx, |view, _| {
            let Some(crate::hosted::Files::Loaded(files)) = view.files(7) else {
                panic!("files load");
            };
            files[0].clone()
        });
        view.update(cx, |view, cx| view.set_viewed(7, &file, true, cx));
        view.read_with(cx, |view, _| {
            assert!(view.is_viewed(7, &file));
            assert!(
                !view.is_viewed(8, &file),
                "another pull request's files are its own"
            );
            let mut changed = file.clone();
            changed.patch = Some("@@ -1 +1 @@\n-old\n+newer".into());
            assert!(!view.is_viewed(7, &changed), "a changed diff is unviewed");
        });
        let saved = std::fs::read_to_string(root.join("viewed-files.json")).unwrap();
        assert!(saved.contains("ada/engine#7"), "{saved}");
        view.update(cx, |view, cx| view.set_viewed(7, &file, false, cx));
        assert!(!view.read_with(cx, |view, _| view.is_viewed(7, &file)));
        view.update(cx, |view, cx| {
            view.set_line_target(
                Some(bonsai_providers::LineTarget {
                    path: "src/sync.rs".into(),
                    old_path: None,
                    old_line: None,
                    new_line: Some(2),
                    start: None,
                }),
                cx,
            );
        });
        let line_composer = view
            .read_with(cx, |view, _| view.line_composer().cloned())
            .expect("the line comment box exists");
        line_composer.update_in(cx, |input, window, cx| input.set_value("Nice", window, cx));
        view.update_in(cx, HostedView::send_line_comment);
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.line_comments(7).len(), 2);
            assert_eq!(view.line_comments(7)[1].line, Some(2));
        });
        let line_sent = client.sent.lock().unwrap().last().unwrap().1.clone();
        assert_eq!(line_sent["commit_id"], "abc7");
        assert_eq!(line_sent["line"], 2);
        view.update(cx, |view, cx| view.set_reply_thread(Some("5".into()), cx));
        line_composer.update_in(cx, |input, window, cx| {
            input.set_value("Because", window, cx);
        });
        view.update_in(cx, HostedView::send_reply);
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            let comments = view.line_comments(7);
            assert_eq!(comments.len(), 3);
            assert_eq!(
                comments[1].comment.body, "Because",
                "the reply follows its thread"
            );
            assert_eq!(comments[1].thread, "5");
            assert_eq!(comments[1].line, Some(1));
        });
        view.update(cx, |view, cx| view.toggle_thread_resolved("5", cx));
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert!(
                view.line_comments(7)
                    .iter()
                    .filter(|c| c.thread == "5")
                    .all(|c| c.resolved)
            );
        });
        // A suggested change starts from the line as it is.
        view.update(cx, |view, cx| {
            view.set_line_target(
                Some(bonsai_providers::LineTarget {
                    path: "src/sync.rs".into(),
                    old_path: None,
                    old_line: None,
                    new_line: Some(2),
                    start: None,
                }),
                cx,
            );
        });
        assert_eq!(
            view.read_with(cx, |view, _| view.target_lines_text()),
            Some("more".to_owned())
        );
        line_composer.update_in(cx, |input, window, cx| {
            input.set_value("Shorter?", window, cx);
        });
        view.update_in(cx, HostedView::insert_suggestion);
        assert_eq!(
            line_composer.read_with(cx, |input, _| input.value().to_string()),
            "Shorter?\n\n```suggestion\nmore\n```"
        );
        // A line comment can wait to go out with the review.
        view.update(cx, |view, cx| {
            view.set_line_target(
                Some(bonsai_providers::LineTarget {
                    path: "src/sync.rs".into(),
                    old_path: None,
                    old_line: None,
                    new_line: Some(3),
                    start: None,
                }),
                cx,
            );
        });
        line_composer.update_in(cx, |input, window, cx| {
            input.set_value("Name this", window, cx);
        });
        view.update_in(cx, HostedView::add_to_review);
        view.read_with(cx, |view, _| {
            assert_eq!(view.drafts(7).len(), 1);
            assert_eq!(view.drafts(7)[0].draft.body, "Name this");
        });
        // Picking rows 1 to 3 (`-old` to `+more`) comments on them all,
        // but a suggestion can't start on a removed line.
        view.update(cx, |view, cx| view.select_lines("src/sync.rs", 3, 1, cx));
        view.read_with(cx, |view, _| {
            assert_eq!(view.selected_rows(7, "src/sync.rs"), Some((1, 3)));
            assert_eq!(view.target_lines_text(), None);
        });
        // From the first added line, a suggestion replaces both.
        view.update(cx, |view, cx| view.select_lines("src/sync.rs", 2, 3, cx));
        assert_eq!(
            view.read_with(cx, |view, _| view.target_lines_text()),
            Some("new\nmore".to_owned())
        );
        line_composer.update_in(cx, |input, window, cx| input.set_value("", window, cx));
        view.update_in(cx, HostedView::insert_suggestion);
        assert_eq!(
            line_composer.read_with(cx, |input, _| input.value().to_string()),
            "```suggestion\nnew\nmore\n```"
        );
        view.update_in(cx, HostedView::add_to_review);
        view.read_with(cx, |view, _| {
            assert_eq!(view.drafts(7).len(), 2);
            assert_eq!(view.selected_rows(7, "src/sync.rs"), None);
        });
        let before = client.sent.lock().unwrap().len();
        view.update_in(cx, |view, window, cx| {
            view.review_from_files(None, window, cx);
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.drafts(7).is_empty()));
        let sent = client.sent.lock().unwrap().clone();
        let reviews: Vec<_> = sent[before..]
            .iter()
            .filter(|(url, _)| url.contains("/pulls/7/"))
            .collect();
        assert_eq!(reviews.len(), 1, "one request sends the review");
        assert!(reviews[0].0.ends_with("/pulls/7/reviews"));
        let review = &reviews[0].1;
        assert_eq!(review["event"], "COMMENT");
        assert_eq!(review["comments"][0]["line"], 3);
        assert_eq!(review["comments"][1]["start_line"], 1);
        assert_eq!(review["comments"][1]["start_side"], "RIGHT");
        assert_eq!(review["comments"][1]["line"], 2);
        assert_eq!(review["comments"][0]["body"], "Name this");
        view.update(cx, |view, cx| view.show_files(false, cx));
        let composer = view
            .read_with(cx, |view, _| view.composer().cloned())
            .expect("the comment box is shown");
        // A reply saved once can be put into the box again later.
        composer.update_in(cx, |input, window, cx| {
            input.set_value("Thanks!\nI'll take a look.", window, cx);
        });
        view.update(cx, HostedView::save_reply);
        view.update(cx, HostedView::save_reply);
        assert_eq!(
            view.read_with(cx, |view, _| view.saved_replies().to_vec()),
            ["Thanks!\nI'll take a look."]
        );
        assert!(
            std::fs::read_to_string(root.join("saved-replies.json"))
                .unwrap()
                .contains("take a look")
        );
        composer.update_in(cx, |input, window, cx| input.set_value("Hi", window, cx));
        view.update_in(cx, |view, window, cx| {
            view.insert_saved_reply("Thanks!", window, cx);
        });
        assert_eq!(
            composer.read_with(cx, |input, _| input.value().to_string()),
            "Hi\n\nThanks!"
        );
        view.update(cx, |view, cx| view.remove_saved_reply(0, cx));
        assert!(view.read_with(cx, |view, _| view.saved_replies().is_empty()));
        composer.update_in(cx, |input, window, cx| {
            input.set_value("Looks good", window, cx);
        });
        view.update_in(cx, HostedView::comment);
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            let Some(crate::hosted::Conversation::Loaded(comments)) = view.conversation(7) else {
                panic!("comments load");
            };
            assert_eq!(comments.len(), 1);
            assert_eq!(comments[0].body, "Looks good");
        });
        assert_eq!(
            composer.read_with(cx, |input, _| input.value().to_string()),
            ""
        );
        assert_eq!(
            client.sent.lock().unwrap().last().unwrap().1["body"],
            "Looks good"
        );

        view.update_in(cx, |view, window, cx| {
            view.review(bonsai_providers::Verdict::Approve, window, cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.reviewed(7), Some(bonsai_providers::Verdict::Approve));
        });
        assert_eq!(
            client.sent.lock().unwrap().last().unwrap().1["event"],
            "APPROVE"
        );

        view.update(cx, HostedView::toggle_open);
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.selected().unwrap().state, ItemState::Closed);
        });
        view.update(cx, HostedView::toggle_open);
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.selected().unwrap().state, ItemState::Open);
        });
        let sent = client.sent.lock().unwrap();
        assert_eq!(sent[sent.len() - 2].1["state"], "closed");
        assert_eq!(sent[sent.len() - 1].1["state"], "open");
    }

    #[gpui_kit::test]
    fn syncs_viewed_files_with_github_and_compares_since_the_last_review(cx: &mut TestAppContext) {
        use bonsai_providers::Method;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "--allow-empty", "-m", "Reviewed"]);
        let reviewed = git(&local, &["rev-parse", "HEAD"]).trim().to_owned();
        git(&local, &["commit", "--allow-empty", "-m", "Pushed since"]);
        let head = git(&local, &["rev-parse", "HEAD"]).trim().to_owned();
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let pull = pull(7, "feature/sync", "ada/engine", false).replace("abc7", &head);
        let client = Arc::new(Routes {
            routes: vec![
                (Method::Get, "/pulls?", format!("[{pull}]")),
                (Method::Get, "/issues/7/comments", "[]".into()),
                (Method::Get, "/pulls/7/comments", "[]".into()),
                (
                    Method::Get,
                    "/pulls/7/reviews",
                    format!(
                        r#"[{{"id":1,"user":{{"login":"ada"}},"state":"COMMENTED","commit_id":"{reviewed}"}},{{"id":2,"user":{{"login":"grace"}},"state":"APPROVED","commit_id":"{head}"}}]"#
                    ),
                ),
                (
                    Method::Get,
                    "/pulls/7/files",
                    r#"[{"filename":"src/sync.rs","status":"modified","additions":2,"deletions":1,"patch":"@@ -1,2 +1,3 @@\n-old\n+new\n+more"},
                        {"filename":"src/bar.rs","status":"modified","additions":1,"deletions":0,"patch":"@@ -1 +1,2 @@\n a\n+b"},
                        {"filename":"README.md","status":"modified","additions":1,"deletions":1,"patch":"@@ -1 +1 @@\n-a\n+b"}]"#
                        .into(),
                ),
                // One answer for every GraphQL request: the viewed files, and
                // the mutations, which read only their own field.
                (
                    Method::Post,
                    "/graphql",
                    r#"{"data":{"repository":{"pullRequest":{"id":"PR_7","files":{"nodes":[{"path":"src/sync.rs","viewerViewedState":"VIEWED"},{"path":"src/bar.rs","viewerViewedState":"UNVIEWED"},{"path":"README.md","viewerViewedState":"DISMISSED"}],"pageInfo":{"hasNextPage":false,"endCursor":null}}}},"markFileAsViewed":{"clientMutationId":null},"unmarkFileAsViewed":{"clientMutationId":null}}}"#.into(),
                ),
            ],
            sent: std::sync::Mutex::new(Vec::new()),
        });
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |view, cx| view.show_files(true, cx));
        cx.run_until_parked();
        let files = view.read_with(cx, |view, _| {
            let Some(crate::hosted::Files::Loaded(files)) = view.files(7) else {
                panic!("files load");
            };
            files.clone()
        });
        let [sync, bar, readme] = files.as_slice() else {
            panic!("three files");
        };
        view.read_with(cx, |view, _| {
            assert!(view.viewed_on_host(7));
            assert!(view.is_viewed(7, sync), "as GitHub has it");
            assert!(!view.is_viewed(7, bar));
            assert!(!view.is_viewed(7, readme));
            assert!(view.changed_since_viewed(7, readme));
            assert_eq!(
                view.since_last_review(7),
                Some((reviewed.clone(), head.clone())),
                "ada's own review, not grace's newer one"
            );
        });

        // Marking a file sends it to GitHub, and keeps nothing here.
        let before = client.sent.lock().unwrap().len();
        view.update(cx, |view, cx| view.set_viewed(7, bar, true, cx));
        assert!(view.read_with(cx, |view, _| view.is_viewed(7, bar)));
        cx.run_until_parked();
        view.update(cx, |view, cx| view.set_viewed(7, sync, false, cx));
        cx.run_until_parked();
        let sent = client.sent.lock().unwrap()[before..].to_vec();
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert!(sent[0].0.ends_with("/graphql"));
        assert!(
            sent[0].1["query"]
                .as_str()
                .unwrap()
                .contains("markFileAsViewed(")
        );
        assert_eq!(sent[0].1["variables"]["id"], "PR_7");
        assert_eq!(sent[0].1["variables"]["path"], "src/bar.rs");
        assert!(
            sent[1].1["query"]
                .as_str()
                .unwrap()
                .contains("unmarkFileAsViewed(")
        );
        view.read_with(cx, |view, _| {
            assert!(view.is_viewed(7, bar));
            assert!(!view.is_viewed(7, sync));
            assert_eq!(view.viewed_error(7), None);
        });
        assert!(
            !root.join("viewed-files.json").exists(),
            "GitHub keeps them, not Bonsai"
        );

        // Changes since the last review open in Compare.
        view.update(cx, |view, cx| {
            let (base, head) = view.since_last_review(7).unwrap();
            view.compare_since_review(7, base, head, cx);
        });
        cx.run_until_parked();
        let compare = workspace
            .read_with(cx, |w, _| w.compare_view())
            .expect("Compare opens");
        compare.read_with(cx, |compare, _| {
            assert_eq!(compare.base(), Some(&reviewed[..12]));
            assert_eq!(compare.head(), Some(&head[..12]));
            assert_eq!(compare.since_review().map(|r| r.number), Some(7));
        });
    }

    #[gpui_kit::test]
    fn edits_a_pull_requests_title_description_and_labels(cx: &mut TestAppContext) {
        use bonsai_providers::Method;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let client = Arc::new(Routes {
            routes: vec![
                (
                    Method::Get,
                    "/pulls?",
                    format!("[{}]", pull(7, "feature/sync", "ada/engine", false)),
                ),
                (
                    Method::Get,
                    "/labels?",
                    r#"[{"name":"bug","color":"d73a4a"},{"name":"ui","color":"a2eeef"}]"#.into(),
                ),
                (Method::Patch, "/issues/7", r#"{"number":7}"#.into()),
                (
                    Method::Post,
                    "/labels",
                    r#"{"name":"needs review","color":"fbca04"}"#.into(),
                ),
            ],
            sent: std::sync::Mutex::new(Vec::new()),
        });
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update_in(cx, HostedView::start_edit);
        let new_label = view.read_with(cx, |view, _| view.editing().unwrap().new_label.clone());
        cx.run_until_parked();
        let title = view.read_with(cx, |view, _| {
            assert!(view.supports_labels());
            let Some(crate::hosted::RepoLabels::Loaded(labels)) = view.repo_labels() else {
                panic!("the repository's labels load");
            };
            assert_eq!(labels.len(), 2);
            view.editing().unwrap().title.clone()
        });
        title.update_in(cx, |input, window, cx| {
            input.set_value("Add the sync bar to the toolbar", window, cx);
        });
        let body = view.read_with(cx, |view, _| view.editing().unwrap().body.clone());
        body.update_in(cx, |input, window, cx| {
            input.set_value("Fetches in the background.\n\n- Shows progress", window, cx);
        });
        view.update(cx, |view, cx| {
            assert_eq!(view.editing().unwrap().labels, ["ui"]);
            view.toggle_edit_label("bug", cx);
            view.toggle_edit_label("ui", cx);
            assert!(view.can_create_labels());
        });
        // A name the repository has is just chosen; a new one is added.
        new_label.update_in(cx, |input, window, cx| input.set_value("UI", window, cx));
        view.update_in(cx, HostedView::create_label);
        new_label.update_in(cx, |input, window, cx| {
            assert_eq!(input.value(), "");
            input.set_value("needs review", window, cx);
        });
        view.update_in(cx, HostedView::create_label);
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.label_error(), None);
            assert_eq!(
                view.editing().unwrap().labels,
                ["bug", "ui", "needs review"]
            );
            let Some(crate::hosted::RepoLabels::Loaded(labels)) = view.repo_labels() else {
                panic!("the repository's labels stay loaded");
            };
            assert_eq!(labels.len(), 3);
        });
        view.update(cx, |view, cx| view.toggle_edit_label("ui", cx));
        view.update(cx, HostedView::save_edit);
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert!(view.editing().is_none(), "saving closes the editor");
            let item = view.selected().unwrap();
            assert_eq!(item.title, "Add the sync bar to the toolbar");
            assert_eq!(item.body, "Fetches in the background.\n\n- Shows progress");
            let names: Vec<_> = item.labels.iter().map(|l| l.name.as_str()).collect();
            assert_eq!(names, ["bug", "needs review"]);
            assert_eq!(item.labels[0].color.as_deref(), Some("d73a4a"));
            assert_eq!(item.labels[1].color.as_deref(), Some("fbca04"));
        });
        let sent = client.sent.lock().unwrap();
        let edit = sent
            .iter()
            .find(|(url, _)| url.ends_with("/issues/7"))
            .unwrap();
        assert_eq!(edit.1["title"], "Add the sync bar to the toolbar");
        assert_eq!(edit.1["labels"], serde_json::json!(["bug", "needs review"]));
        let created = sent
            .iter()
            .find(|(url, _)| url.ends_with("/labels"))
            .unwrap();
        assert_eq!(created.1["name"], "needs review");
        assert_eq!(
            edit.1["body"],
            "Fetches in the background.\n\n- Shows progress"
        );
    }

    #[gpui_kit::test]
    fn shows_the_branchs_pull_request_in_the_title_bar(cx: &mut TestAppContext) {
        use bonsai_providers::Method;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(&local, &["switch", "-q", "-c", "feature/sync"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let client = Arc::new(Routes {
            routes: vec![
                (
                    Method::Get,
                    "/pulls?",
                    format!(
                        "[{},{}]",
                        pull(6, "feature/sync", "grace/engine", false),
                        pull(7, "feature/sync", "ada/engine", false)
                    ),
                ),
                (
                    Method::Get,
                    "/commits/abc7/check-runs",
                    r#"{"check_runs":[{"name":"core","status":"in_progress","conclusion":null,"html_url":null}]}"#.into(),
                ),
                // The commit's statuses, which are checks too: none.
                (
                    Method::Get,
                    "/status?",
                    r#"{"state":"success","statuses":[]}"#.into(),
                ),
            ],
            sent: std::sync::Mutex::new(Vec::new()),
        });
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        let pull = workspace.read_with(cx, |w, cx| {
            w.tabs[w.active].branch_pull.read(cx).found().cloned()
        });
        let pull = pull.expect("the branch's pull request is found");
        assert_eq!(pull.number, 7, "not the fork's");
        let badge = workspace.read_with(cx, |w, cx| {
            w.tabs[w.active]
                .branch_pull
                .read(cx)
                .badge("feature/sync")
                .map(|badge| badge.number)
        });
        assert_eq!(badge, Some(7), "the sidebar badge skips the fork's too");
        assert_eq!(
            pull.checks.map(|(state, _)| state),
            Some(bonsai_providers::CheckState::Pending)
        );
        workspace.update(cx, |workspace, cx| workspace.show_branch_pull(7, cx));
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.read_with(cx, |view, _| {
            assert_eq!(view.selected().map(|item| item.number), Some(7));
        });
    }

    #[gpui_kit::test]
    fn shows_a_commits_ci_checks(cx: &mut TestAppContext) {
        use bonsai_providers::Method;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let local = root.join("engine");
        Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
        git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        let head = git(&local, &["rev-parse", "HEAD"]);
        git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/ada/engine.git",
            ],
        );
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(&root, &store);
        let route = Box::leak(format!("/commits/{head}/check-runs").into_boxed_str());
        let client = Arc::new(Routes {
            routes: vec![
                (
                    Method::Get,
                    route,
                    r#"{"check_runs":[{"name":"core","status":"completed","conclusion":"success","html_url":"https://github.com/ada/engine/runs/1"},{"name":"macos","status":"completed","conclusion":"failure","html_url":"https://github.com/ada/engine/actions/runs/77/job/5"}]}"#.into(),
                ),
                // The commit's statuses, which are checks too: none.
                (
                    Method::Get,
                    "/status?",
                    r#"{"state":"success","statuses":[]}"#.into(),
                ),
                (
                    Method::Post,
                    "/repos/ada/engine/actions/runs/77/rerun-failed-jobs",
                    "{}".into(),
                ),
            ],
            sent: std::sync::Mutex::new(Vec::new()),
        });
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.open_path(&local, true, cx).unwrap();
            // Set after the tab opens: the open diff pane picks it up.
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(&root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
        });
        cx.run_until_parked();
        let diff = workspace.read_with(cx, |w, _| w.tabs[w.active].diff.clone());
        let oid = bonsai_git::Oid::new(head);
        diff.update(cx, |diff, cx| {
            diff.show(
                Some(bonsai_git::DiffTarget::Commit(oid.clone())),
                "Start".into(),
                cx,
            );
        });
        cx.run_until_parked();
        diff.read_with(cx, |diff, _| {
            let Some(crate::hosted::Checks::Loaded(checks)) = diff.commit_checks(&oid) else {
                panic!("checks load: {:?}", diff.commit_checks(&oid));
            };
            assert_eq!(checks.len(), 2);
            assert_eq!(checks[1].state, bonsai_providers::CheckState::Failure);
        });

        // Re-run Failed starts the failed workflow run again, then reads the
        // checks once more.
        diff.update(cx, |diff, cx| diff.rerun_failed_checks(&oid, cx));
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(4));
        cx.run_until_parked();
        diff.read_with(cx, |diff, _| {
            assert_eq!(diff.rerun_error(&oid), None);
            assert!(matches!(
                diff.commit_checks(&oid),
                Some(crate::hosted::Checks::Loaded(_))
            ));
        });
    }

    /// Answers like [`Routes`], from routes a test can change, counting
    /// the requests for each.
    #[derive(Default)]
    struct Live {
        routes: std::sync::Mutex<Vec<(bonsai_providers::Method, &'static str, String)>>,
        asked: std::sync::Mutex<Vec<String>>,
        sent: std::sync::Mutex<Vec<(String, serde_json::Value)>>,
    }

    impl Live {
        fn set(&self, method: bonsai_providers::Method, key: &'static str, body: String) {
            let mut routes = self.routes.lock().unwrap();
            routes.retain(|(m, k, _)| !(*m == method && *k == key));
            routes.push((method, key, body));
        }

        fn asked(&self, part: &str) -> usize {
            self.asked
                .lock()
                .unwrap()
                .iter()
                .filter(|url| url.contains(part))
                .count()
        }
    }

    impl HttpClient for Live {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
            self.asked.lock().unwrap().push(request.url.clone());
            if !request.body.is_empty() {
                self.sent.lock().unwrap().push((
                    request.url.clone(),
                    serde_json::from_slice(&request.body).unwrap_or_default(),
                ));
            }
            let body = self
                .routes
                .lock()
                .unwrap()
                .iter()
                .find(|(method, key, _)| *method == request.method && request.url.contains(key))
                .map(|(_, _, body)| body.clone());
            Box::pin(async move {
                body.map(|body| Response {
                    status: 200,
                    headers: Vec::new(),
                    body: body.into_bytes(),
                })
                .ok_or_else(|| format!("unexpected request: {}", request.url))
            })
        }
    }

    fn comment(id: u64, login: &str, body: &str) -> String {
        format!(
            r#"{{"id":{id},"user":{{"login":"{login}"}},"body":"{body}","created_at":"2026-11-12T09:00:00Z"}}"#
        )
    }

    /// Pull request 7 of `ada/engine` with its head at `sha`.
    fn pull_at(sha: &str, updated: &str) -> String {
        pull(7, "feature/sync", "ada/engine", false)
            .replace("\"sha\":\"abc7\"", &format!("\"sha\":\"{sha}\""))
            .replace("2026-11-12T09:00:00Z", updated)
    }

    /// A repository with `origin` on GitHub, Ada's account, and its pull
    /// requests shown with pull request 7 selected.
    fn open_pulls<'a>(
        cx: &'a mut TestAppContext,
        root: &std::path::Path,
        client: Arc<Live>,
    ) -> (
        gpui_kit::Entity<super::Workspace>,
        &'a mut gpui_kit::VisualTestContext,
        gpui_kit::Entity<HostedView>,
    ) {
        use bonsai_providers::Method;
        let local = root.join("engine");
        if !local.exists() {
            Repository::init(&Git::locate(None).unwrap(), &local, Some("main")).unwrap();
            git(&local, &["commit", "-q", "--allow-empty", "-m", "Start"]);
            git(
                &local,
                &[
                    "remote",
                    "add",
                    "origin",
                    "https://github.com/ada/engine.git",
                ],
            );
        }
        let store: Arc<dyn TokenStore> = Arc::new(MemoryStore::default());
        ada(root, &store);
        client.set(
            Method::Get,
            "/pulls?",
            format!("[{}]", pull_at("abc7", "2026-11-12T09:00:00Z")),
        );
        client.set(Method::Get, "/pulls/7/files", r#"[{"filename":"src/sync.rs","status":"modified","additions":2,"deletions":1,"patch":"@@ -1,2 +1,3 @@\n-old\n+new\n+more"}]"#.into());
        client.set(Method::Get, "/pulls/7/comments", "[]".into());
        client.set(Method::Get, "/pulls/7/commits", "[]".into());
        client.set(Method::Get, "/check-runs", r#"{"check_runs":[]}"#.into());
        client.set(Method::Post, "/pulls/7/reviews", "{}".into());
        client.set(Method::Get, "/pulls/7/reviews", "[]".into());
        if client.asked("/issues/7/comments") == 0 {
            client.set(
                Method::Get,
                "/issues/7/comments",
                format!("[{}]", comment(1, "grace", "First")),
            );
        }
        let (workspace, cx) = setup(cx, Session::default(), None);
        workspace.update(cx, |workspace, cx| {
            workspace.set_hosted_env(
                HostedEnv {
                    accounts_path: accounts_path(root),
                    store,
                    client: client.clone(),
                },
                cx,
            );
            workspace.open_path(&local, true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        view.update(cx, |view, cx| view.select(7, cx));
        view.update(cx, HostedView::load_conversation);
        cx.run_until_parked();
        (workspace, cx, view)
    }

    fn bodies(
        view: &gpui_kit::Entity<HostedView>,
        cx: &mut gpui_kit::VisualTestContext,
    ) -> Vec<String> {
        view.read_with(cx, |view, _| match view.conversation(7) {
            Some(crate::hosted::Conversation::Loaded(comments)) => {
                comments.iter().map(|c| c.body.clone()).collect()
            }
            other => panic!("the conversation shows: {other:?}"),
        })
    }

    #[gpui_kit::test]
    fn reload_reads_an_opened_pull_request_again_without_emptying_it(cx: &mut TestAppContext) {
        use bonsai_providers::Method;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let client = Arc::new(Live::default());
        let (_workspace, cx, view) = open_pulls(cx, &root, client.clone());
        assert_eq!(bodies(&view, cx), ["First"]);
        let composer = view
            .read_with(cx, |view, _| view.composer().cloned())
            .expect("the comment box is shown");
        composer.update_in(cx, |input, window, cx| {
            input.set_value("Half a thought", window, cx);
        });

        // A teammate replies; the pull request's time doesn't even move.
        client.set(
            Method::Get,
            "/issues/7/comments",
            format!(
                "[{},{}]",
                comment(1, "grace", "First"),
                comment(2, "grace", "Second")
            ),
        );
        view.update(cx, |view, cx| {
            view.reload(cx);
            assert_eq!(view.items().len(), 1, "the rows stay while it reads");
        });
        assert_eq!(
            bodies(&view, cx),
            ["First"],
            "the old conversation stays meanwhile"
        );
        cx.run_until_parked();
        assert_eq!(bodies(&view, cx), ["First", "Second"]);
        view.read_with(cx, |view, _| assert_eq!(view.selected_number(), Some(7)));
        assert_eq!(
            composer.read_with(cx, |input, _| input.value().to_string()),
            "Half a thought",
            "what was being written stays"
        );

        // Coming back to the window reads it again, but not straight away.
        client.set(
            Method::Get,
            "/issues/7/comments",
            format!(
                "[{},{},{}]",
                comment(1, "grace", "First"),
                comment(2, "grace", "Second"),
                comment(3, "grace", "Third")
            ),
        );
        let now = std::time::Instant::now();
        view.update(cx, |view, cx| view.window_activated_at(now, cx));
        cx.run_until_parked();
        assert_eq!(
            bodies(&view, cx),
            ["First", "Second"],
            "read less than a minute ago"
        );
        view.update(cx, |view, cx| {
            view.window_activated_at(now + std::time::Duration::from_secs(61), cx);
        });
        cx.run_until_parked();
        assert_eq!(bodies(&view, cx), ["First", "Second", "Third"]);

        // A new push reads the commits and files again too.
        view.update(cx, |view, cx| {
            view.show_section(crate::hosted::DetailSection::Commits, cx);
        });
        cx.run_until_parked();
        let commits = client.asked("/pulls/7/commits");
        client.set(
            Method::Get,
            "/pulls?",
            format!("[{}]", pull_at("def7", "2026-11-13T09:00:00Z")),
        );
        view.update(cx, HostedView::reload);
        cx.run_until_parked();
        assert_eq!(client.asked("/pulls/7/commits"), commits + 1);
    }

    #[gpui_kit::test]
    fn unsent_comments_outlast_the_tab_and_mark_an_older_commit(cx: &mut TestAppContext) {
        use bonsai_providers::Method;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let client = Arc::new(Live::default());
        let (workspace, cx, view) = open_pulls(cx, &root, client.clone());
        view.update(cx, |view, cx| view.show_files(true, cx));
        cx.run_until_parked();
        view.update(cx, |view, cx| {
            view.set_line_target(
                Some(bonsai_providers::LineTarget {
                    path: "src/sync.rs".into(),
                    old_path: None,
                    old_line: None,
                    new_line: Some(3),
                    start: None,
                }),
                cx,
            );
        });
        let line_composer = view
            .read_with(cx, |view, _| view.line_composer().cloned())
            .unwrap();
        line_composer.update_in(cx, |input, window, cx| {
            input.set_value("Name this", window, cx);
        });
        view.update_in(cx, HostedView::add_to_review);
        let composer = view
            .read_with(cx, |view, _| view.composer().cloned())
            .unwrap();
        composer.update_in(cx, |input, window, cx| {
            input.set_value("Half a thought", window, cx);
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(500));
        cx.run_until_parked();
        let saved = std::fs::read_to_string(root.join("unsent-comments.json")).unwrap();
        assert!(
            saved.contains("github.com/ada ada/engine pull#7"),
            "{saved}"
        );
        assert!(saved.contains("Half a thought"), "{saved}");

        // Closing the tab and opening the repository again makes a new view.
        workspace.update(cx, |workspace, cx| {
            workspace.close_tab(0, cx);
            workspace.open_path(&root.join("engine"), true, cx).unwrap();
        });
        cx.run_until_parked();
        cx.dispatch_action(commands::ShowPullRequests);
        cx.run_until_parked();
        let reopened = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
        assert_ne!(reopened, view, "a new view");
        reopened.update(cx, |view, cx| view.select(7, cx));
        cx.run_until_parked();
        reopened.read_with(cx, |view, _| {
            assert_eq!(view.drafts(7).len(), 1);
            assert_eq!(view.drafts(7)[0].draft.body, "Name this");
            assert_eq!(view.drafts(7)[0].head.as_deref(), Some("abc7"));
            assert!(!view.is_stale_draft(7, &view.drafts(7)[0]));
        });
        let composer = reopened
            .read_with(cx, |view, _| view.composer().cloned())
            .unwrap();
        assert_eq!(
            composer.read_with(cx, |input, _| input.value().to_string()),
            "Half a thought"
        );

        // Someone pushes, and the file's diff changes: the draft stays,
        // marked, and isn't sent.
        client.set(
            Method::Get,
            "/pulls?",
            format!("[{}]", pull_at("def7", "2026-11-13T09:00:00Z")),
        );
        client.set(Method::Get, "/pulls/7/files", r#"[{"filename":"src/sync.rs","status":"modified","additions":3,"deletions":1,"patch":"@@ -1,2 +1,4 @@\n-old\n+new\n+more\n+still more"}]"#.into());
        reopened.update(cx, HostedView::reload);
        cx.run_until_parked();
        reopened.read_with(cx, |view, _| {
            assert_eq!(view.drafts(7).len(), 1, "kept, not re-anchored");
            assert!(view.is_stale_draft(7, &view.drafts(7)[0]));
            assert_eq!(view.current_drafts(7), []);
        });
        reopened.update_in(cx, |view, window, cx| {
            view.submit_review(
                None,
                "Looks good".into(),
                crate::hosted::ReviewBox::Conversation,
                window,
                cx,
            );
        });
        cx.run_until_parked();
        let sent = client.sent.lock().unwrap().clone();
        let review = &sent
            .iter()
            .find(|(url, _)| url.ends_with("/pulls/7/reviews"))
            .unwrap()
            .1;
        assert_eq!(review["commit_id"], "def7");
        assert!(
            review["comments"].as_array().is_none_or(Vec::is_empty),
            "the older commit's draft stays behind: {review}"
        );
        reopened.read_with(cx, |view, _| assert_eq!(view.drafts(7).len(), 1));

        // Discarded: it goes from the file too.
        reopened.update(cx, |view, cx| view.discard_drafts(7, cx));
        let saved = std::fs::read_to_string(root.join("unsent-comments.json")).unwrap();
        assert!(!saved.contains("Name this"), "{saved}");
    }

    #[gpui_kit::test]
    fn a_refresh_keeps_the_shown_pull_request_and_closing_keeps_its_comment(
        cx: &mut TestAppContext,
    ) {
        use bonsai_providers::Method;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let client = Arc::new(Live::default());
        let (workspace, cx, view) = open_pulls(cx, &root, client.clone());
        let composer = view
            .read_with(cx, |view, _| view.composer().cloned())
            .unwrap();
        composer.update_in(cx, |input, window, cx| {
            input.set_value("Half a thought", window, cx);
        });
        cx.run_until_parked();

        // The list's first page no longer holds it, as when it was merged
        // or was on a later page: it stays shown, with what is written.
        client.set(Method::Get, "/pulls?", "[]".into());
        view.update(cx, HostedView::reload);
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.selected().map(|item| item.number), Some(7));
        });
        assert_eq!(bodies(&view, cx), ["First"]);
        assert_eq!(
            composer.read_with(cx, |input, _| input.value().to_string()),
            "Half a thought"
        );

        // Closed before typing paused: the comment is kept all the same.
        composer.update_in(cx, |input, window, cx| {
            input.set_value("A whole thought", window, cx);
        });
        workspace.update(cx, |workspace, cx| workspace.close_tab(0, cx));
        drop((view, composer));
        cx.run_until_parked();
        let saved = std::fs::read_to_string(root.join("unsent-comments.json")).unwrap();
        assert!(saved.contains("A whole thought"), "{saved}");
    }
}

#[gpui_kit::test]
fn reflog_finds_a_lost_commit_shows_it_and_restores_it(cx: &mut TestAppContext) {
    use crate::{reflog_view::ReflogView, refs::RefDialog};
    let dir = tempfile::tempdir().unwrap();
    let path = repository(dir.path(), "engine");
    let git = |args: &[&str]| {
        let git = Git::locate(None).unwrap();
        git.run(&git.command(args.iter().copied()).cwd(&path))
            .unwrap()
            .stdout_lossy()
    };
    for (key, value) in [
        ("user.name", "Ada Lovelace"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        git(&["config", key, value]);
    }
    git(&["commit", "-q", "--allow-empty", "-m", "First"]);
    std::fs::write(path.join("engine.md"), "Draft\n").unwrap();
    git(&["add", "engine.md"]);
    git(&["commit", "-q", "-m", "Draft the engine"]);
    let lost = git(&["rev-parse", "HEAD"]).trim().to_owned();
    git(&["reset", "-q", "--hard", "HEAD~1"]);
    let session = Session {
        tabs: vec![path.clone()],
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);

    cx.dispatch_action(commands::ShowReflog);
    cx.run_until_parked();
    let reflog = workspace.read_with(cx, |w, _| {
        assert_eq!(w.section(), Section::Reflog);
        w.reflog_view().unwrap()
    });
    reflog.read_with(cx, |reflog, _| {
        let entries = reflog.entries();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].describe(), "Reset to HEAD~1");
        assert!(!entries[0].lost);
        assert_eq!(entries[1].oid.as_str(), lost);
        assert!(entries[1].lost);
    });

    reflog.update(cx, |reflog, cx| reflog.select(Some(1), cx));
    cx.run_until_parked();
    workspace.read_with(cx, |w, cx| {
        let diff = w.tabs[w.active].diff.read(cx);
        assert_eq!(
            diff.target(),
            Some(&bonsai_git::DiffTarget::Commit(bonsai_git::Oid::new(
                lost.clone()
            ))),
            "shows the lost commit"
        );
    });

    reflog.update(cx, ReflogView::restore_as_branch);
    workspace.read_with(cx, |w, cx| {
        let refs = w.tabs[w.active].refs.read(cx);
        assert_eq!(
            refs.dialog(),
            Some(&RefDialog::CreateBranch {
                start: Some(lost.clone())
            }),
            "asks for the new branch's name"
        );
    });

    reflog.update(cx, ReflogView::cherry_pick);
    cx.run_until_parked();
    assert_eq!(
        git(&["log", "-1", "--format=%s"]).trim(),
        "Draft the engine"
    );
    reflog.read_with(cx, |reflog, _| {
        assert_eq!(reflog.entries()[0].describe(), "Cherry-picked", "reloads");
    });
}

#[gpui_kit::test]
fn compare_on_the_main_branch_starts_from_its_upstream(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = repository(dir.path(), "engine");
    let remote = dir.path().join("remote.git");
    let git = |cwd: &std::path::Path, args: &[&str]| {
        let git = Git::locate(None).unwrap();
        git.run(&git.command(args.iter().copied()).cwd(cwd))
            .unwrap();
    };
    git(
        dir.path(),
        &["init", "-q", "--bare", "-b", "main", "remote.git"],
    );
    for (key, value) in [
        ("user.name", "Ada Lovelace"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        git(&path, &["config", key, value]);
    }
    git(&path, &["commit", "-q", "--allow-empty", "-m", "Start"]);
    git(
        &path,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&path, &["push", "-q", "-u", "origin", "main"]);
    git(&path, &["commit", "-q", "--allow-empty", "-m", "Unpushed"]);
    let session = Session {
        tabs: vec![path.clone()],
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);
    cx.run_until_parked();
    cx.dispatch_action(commands::ShowCompare);
    cx.run_until_parked();
    let compare = workspace.read_with(cx, |w, _| w.compare_view().unwrap());
    compare.read_with(cx, |compare, _| {
        assert_eq!(compare.base(), Some("origin/main"));
        assert_eq!(compare.head(), Some("main"));
        let comparison = compare.comparison().expect("compares");
        assert_eq!((comparison.ahead_count, comparison.behind_count), (1, 0));
    });
}

#[gpui_kit::test]
fn compare_lists_both_sides_and_shows_all_changes_or_one_commit(cx: &mut TestAppContext) {
    use crate::compare_view::{CompareView, Selection};
    use bonsai_git::{DiffTarget, Oid};
    let dir = tempfile::tempdir().unwrap();
    let path = repository(dir.path(), "engine");
    let git = |args: &[&str]| {
        let git = Git::locate(None).unwrap();
        git.run(&git.command(args.iter().copied()).cwd(&path))
            .unwrap()
            .stdout_lossy()
            .trim()
            .to_owned()
    };
    for (key, value) in [
        ("user.name", "Ada Lovelace"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        git(&["config", key, value]);
    }
    let commit = |file: &str, message: &str| {
        std::fs::write(path.join(file), format!("{message}\n")).unwrap();
        git(&["add", file]);
        git(&["commit", "-q", "-m", message]);
    };
    commit("README.md", "Start");
    let start = git(&["rev-parse", "HEAD"]);
    git(&["checkout", "-q", "-b", "feature"]);
    commit("a.rs", "Add a");
    commit("b.rs", "Add b");
    let feature = git(&["rev-parse", "HEAD"]);
    git(&["checkout", "-q", "main"]);
    commit("main.rs", "Add main");
    git(&["checkout", "-q", "feature"]);
    let session = Session {
        tabs: vec![path.clone()],
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);
    cx.run_until_parked();

    cx.dispatch_action(commands::ShowCompare);
    cx.run_until_parked();
    let compare = workspace.read_with(cx, |w, _| {
        assert_eq!(w.section(), Section::Compare);
        w.compare_view().unwrap()
    });
    compare.read_with(cx, |compare, _| {
        assert_eq!(compare.base(), Some("main"), "the main branch");
        assert_eq!(compare.head(), Some("feature"), "the current branch");
        let comparison = compare.comparison().expect("compares");
        assert_eq!((comparison.ahead_count, comparison.behind_count), (2, 1));
        assert_eq!(comparison.files_changed, 2);
        assert_eq!(compare.selected(), Some(&Selection::AllChanges));
    });
    let shown = |cx: &mut VisualTestContext| {
        workspace.read_with(cx, |w, cx| w.tabs[w.active].diff.read(cx).target().cloned())
    };
    assert_eq!(
        shown(cx),
        Some(DiffTarget::Range {
            from: Oid::new(start),
            to: Oid::new(feature.clone()),
        }),
        "everything feature changed since it left main"
    );

    let add_b = Oid::new(feature);
    compare.update(cx, |compare, cx| {
        compare.select(Some(Selection::Commit(add_b.clone())), cx);
    });
    cx.run_until_parked();
    assert_eq!(shown(cx), Some(DiffTarget::Commit(add_b)));

    compare.update(cx, CompareView::swap);
    cx.run_until_parked();
    compare.read_with(cx, |compare, _| {
        assert_eq!(compare.base(), Some("feature"));
        let comparison = compare.comparison().unwrap();
        assert_eq!((comparison.ahead_count, comparison.behind_count), (1, 2));
        assert_eq!(comparison.ahead[0].summary, "Add main");
    });

    git(&["checkout", "-q", "main"]);
    workspace.update(cx, |w, cx| {
        w.tabs[w.active]
            .model
            .update(cx, crate::repository::RepositoryModel::refresh);
    });
    cx.run_until_parked();
    workspace.update(cx, |w, cx| {
        w.compare("main".into(), "feature".into(), cx);
    });
    cx.run_until_parked();
    compare.update(cx, CompareView::merge);
    cx.run_until_parked();
    assert_eq!(
        git(&["rev-list", "--count", "main..feature"]),
        "0",
        "merged feature into main"
    );
}

#[gpui_kit::test]
fn resolves_a_conflict_in_the_merge_tool(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = repository(dir.path(), "engine");
    let git = |args: &[&str]| {
        let git = Git::locate(None).unwrap();
        git.run_unchecked(&git.command(args.iter().copied()).cwd(&path))
            .unwrap()
            .stdout_lossy()
            .trim()
            .to_owned()
    };
    for (key, value) in [
        ("user.name", "Ada Lovelace"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
        // A merge tool that takes their side and says it's done.
        ("merge.tool", "theirs"),
        ("mergetool.theirs.cmd", r#"cp "$REMOTE" "$MERGED""#),
        ("mergetool.theirs.trustExitCode", "true"),
        ("mergetool.keepBackup", "false"),
    ] {
        git(&["config", key, value]);
    }
    let commit = |text: &str, message: &str| {
        std::fs::write(path.join("app.rs"), text).unwrap();
        git(&["add", "app.rs"]);
        git(&["commit", "-q", "-m", message]);
    };
    commit("start\n", "Start");
    git(&["checkout", "-q", "-b", "feature"]);
    commit("feature\n", "Feature");
    git(&["checkout", "-q", "main"]);
    commit("main\n", "Main");
    git(&["merge", "-q", "feature"]);
    let session = Session {
        tabs: vec![path.clone()],
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);
    cx.run_until_parked();
    let conflict = workspace.read_with(cx, |w, _| w.tabs[w.active].conflict.clone());
    conflict.update(cx, crate::conflict_view::ConflictView::open_merge_tool);
    cx.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(path.join("app.rs")).unwrap(),
        "feature\n"
    );
    assert_eq!(git(&["status", "--porcelain"]), "M  app.rs");
    workspace.read_with(cx, |w, cx| {
        assert!(!w.tabs[w.active].conflict.read(cx).is_shown());
    });
}

#[gpui_kit::test]
fn resolves_a_conflicted_file_one_conflict_at_a_time(cx: &mut TestAppContext) {
    use bonsai_git::Resolution;
    let dir = tempfile::tempdir().unwrap();
    let path = repository(dir.path(), "engine");
    let git = |args: &[&str]| {
        let git = Git::locate(None).unwrap();
        git.run_unchecked(&git.command(args.iter().copied()).cwd(&path))
            .unwrap()
            .stdout_lossy()
            .trim()
            .to_owned()
    };
    for (key, value) in [
        ("user.name", "Ada Lovelace"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        git(&["config", key, value]);
    }
    let commit = |text: &str, message: &str| {
        std::fs::write(path.join("app.rs"), text).unwrap();
        git(&["add", "app.rs"]);
        git(&["commit", "-q", "-m", message]);
    };
    commit("a\nsame\nsame\nsame\nsame\nb\n", "Start");
    git(&["checkout", "-q", "-b", "feature"]);
    commit("a-feature\nsame\nsame\nsame\nsame\nb-feature\n", "Feature");
    git(&["checkout", "-q", "main"]);
    commit("a-main\nsame\nsame\nsame\nsame\nb-main\n", "Main");
    git(&["merge", "-q", "feature"]);
    let session = Session {
        tabs: vec![path.clone()],
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);
    cx.run_until_parked();

    let conflict = workspace.read_with(cx, |w, cx| {
        let conflict = w.tabs[w.active].conflict.clone();
        assert!(
            conflict.read(cx).is_shown(),
            "the resolver replaces the diff"
        );
        conflict
    });
    conflict.read_with(cx, |conflict, _| {
        assert_eq!(conflict.path(), Some(&std::path::PathBuf::from("app.rs")));
        assert_eq!(conflict.conflicts(), 2);
    });

    conflict.update(cx, |conflict, cx| {
        conflict.resolve(0, Some(Resolution::Theirs), cx);
        conflict.save(cx);
    });
    cx.run_until_parked();
    conflict.read_with(cx, |conflict, _| {
        assert_eq!(conflict.conflicts(), 1, "the saved one is plain text now");
        assert_eq!(conflict.resolved(), 0);
    });
    assert!(git(&["status", "--porcelain"]).starts_with("UU"));

    conflict.update(cx, |conflict, cx| {
        conflict.resolve(0, Some(Resolution::Both), cx);
        conflict.save(cx);
    });
    cx.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(path.join("app.rs")).unwrap(),
        "a-feature\nsame\nsame\nsame\nsame\nb-main\nb-feature\n"
    );
    assert_eq!(
        git(&["status", "--porcelain"]),
        "M  app.rs",
        "marked resolved"
    );
    workspace.read_with(cx, |w, cx| {
        assert!(
            !w.tabs[w.active].conflict.read(cx).is_shown(),
            "back to the diff once resolved"
        );
    });
}

#[gpui_kit::test]
fn forgets_a_remembered_resolution_to_choose_again(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = repository(dir.path(), "engine");
    let git = |args: &[&str]| {
        let git = Git::locate(None).unwrap();
        git.run_unchecked(&git.command(args.iter().copied()).cwd(&path))
            .unwrap()
            .stdout_lossy()
            .trim()
            .to_owned()
    };
    for (key, value) in [
        ("user.name", "Ada Lovelace"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
        ("rerere.enabled", "true"),
    ] {
        git(&["config", key, value]);
    }
    let commit = |text: &str, message: &str| {
        std::fs::write(path.join("app.rs"), text).unwrap();
        git(&["add", "app.rs"]);
        git(&["commit", "-q", "-m", message]);
    };
    commit("start\n", "Start");
    git(&["checkout", "-q", "-b", "feature"]);
    commit("feature\n", "Feature");
    git(&["checkout", "-q", "main"]);
    commit("main\n", "Main");
    // Resolved once, wrongly, and remembered.
    git(&["merge", "-q", "feature"]);
    commit("wrong\n", "Merge");
    git(&["reset", "-q", "--hard", "HEAD~1"]);
    git(&["merge", "-q", "feature"]);
    assert_eq!(
        std::fs::read_to_string(path.join("app.rs")).unwrap(),
        "wrong\n"
    );
    let session = Session {
        tabs: vec![path.clone()],
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);
    cx.run_until_parked();

    let conflict = workspace.read_with(cx, |w, _| w.tabs[w.active].conflict.clone());
    conflict.read_with(cx, |conflict, _| {
        assert_eq!(conflict.conflicts(), 0);
        assert!(conflict.is_remembered());
    });
    conflict.update(cx, crate::conflict_view::ConflictView::forget_resolution);
    cx.run_until_parked();
    let text = std::fs::read_to_string(path.join("app.rs")).unwrap();
    assert!(text.contains("<<<<<<<"), "{text}");
    conflict.read_with(cx, |conflict, _| {
        assert_eq!(conflict.conflicts(), 1, "the conflict is back");
        assert!(!conflict.is_remembered());
    });
}

#[gpui_kit::test]
fn app_sheets_open_from_their_commands(cx: &mut TestAppContext) {
    use crate::app_sheets::AppSheet;
    let (workspace, cx) = setup(cx, Session::default(), None);
    cx.dispatch_action(commands::ShowAbout);
    workspace.read_with(cx, |w, _| assert_eq!(w.app_sheet(), Some(&AppSheet::About)));
    cx.dispatch_action(commands::ShowKeyboardShortcuts);
    workspace.read_with(cx, |w, _| {
        assert_eq!(w.app_sheet(), Some(&AppSheet::Shortcuts));
    });
    cx.dispatch_action(commands::ShowReleaseNotes);
    workspace.read_with(cx, |w, _| {
        let Some(AppSheet::WhatsNew { version, notes }) = w.app_sheet() else {
            panic!("What's New should show");
        };
        assert_eq!(version.as_ref(), env!("CARGO_PKG_VERSION"));
        assert!(notes.contains(env!("CARGO_PKG_VERSION")));
    });
}

#[gpui_kit::test]
fn says_whats_new_once_after_an_update(cx: &mut TestAppContext) {
    let session = Session {
        last_version: Some("0.1.0".into()),
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);
    workspace.update(cx, |w, cx| {
        w.greet_update(cx);
        assert_eq!(
            w.session().last_version.as_deref(),
            Some(env!("CARGO_PKG_VERSION"))
        );
        assert!(w.toasts.read(cx).contains("workspace.updated"));
        w.toasts.update(cx, |toasts, cx| {
            toasts.dismiss(&"workspace.updated".into(), cx);
        });
    });
    cx.run_until_parked();
    // The same version again says nothing.
    workspace.update(cx, |w, cx| {
        w.greet_update(cx);
        assert!(!w.toasts.read(cx).contains("workspace.updated"));
    });
}

#[gpui_kit::test]
fn a_first_launch_says_nothing_about_updates(cx: &mut TestAppContext) {
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |w, cx| {
        w.greet_update(cx);
        assert!(w.session().last_version.is_some());
        assert!(!w.toasts.read(cx).contains("workspace.updated"));
    });
}

#[gpui_kit::test]
fn open_recent_and_clear_recents(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let alpha = repository(dir.path(), "alpha");
    let session = Session {
        recents: vec![alpha.clone()],
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);
    cx.dispatch_action(commands::OpenRecent(alpha));
    workspace.read_with(cx, |w, _| assert_eq!(w.tab_titles(), ["alpha"]));
    cx.dispatch_action(commands::ClearRecents);
    workspace.read_with(cx, |w, _| {
        assert_eq!(w.session().recents, Vec::<std::path::PathBuf>::new());
    });
}

#[gpui_kit::test]
fn compares_the_branch_with_its_version_before_an_amend(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "mill");
    let git = Git::locate(None).unwrap();
    let run = |args: &[&str]| {
        let mut full = vec![
            "-c",
            "user.name=Ada Lovelace",
            "-c",
            "user.email=ada@example.com",
            "-c",
            "commit.gpgsign=false",
        ];
        full.extend(args);
        git.run(&git.command(full).cwd(&root)).unwrap();
    };
    std::fs::write(root.join("mill.txt"), "grind\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "Start the mill"]);
    std::fs::write(root.join("mill.txt"), "grind\nsift\n").unwrap();
    run(&["commit", "-q", "-a", "-m", "Sift the flour"]);
    std::fs::write(root.join("mill.txt"), "grind\nsift finely\n").unwrap();
    run(&["commit", "-q", "-a", "--amend", "--no-edit"]);
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(commands::CompareBranchVersions);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.branch_versions_dialog().cloned().unwrap()
    });
    dialog.read_with(cx, |dialog, _| {
        assert_eq!(dialog.versions().len(), 1);
        assert_eq!(dialog.versions()[0].label, "Before amending");
        let commits = dialog.commits();
        assert_eq!(commits.len(), 1, "{commits:?}");
        assert_eq!(commits[0].change, bonsai_git::VersionChange::Changed);
        assert_eq!(commits[0].summary, "Sift the flour");
        assert!(
            commits[0].interdiff.contains("++sift finely"),
            "{}",
            commits[0].interdiff
        );
        assert_eq!(super::tally(commits), "1 changed");
    });
}

#[test]
fn recent_rows_describe_changes_and_sync() {
    use bonsai_git::Summary;
    let words = |changes, ahead_behind| {
        super::recent_summary_text(&Summary {
            branch: Some("main".into()),
            changes,
            ahead_behind,
        })
    };
    assert_eq!(words(0, None), (None, None));
    assert_eq!(words(1, Some((0, 0))), (Some("1 change".into()), None));
    assert_eq!(
        words(3, Some((1, 2))),
        (Some("3 changes".into()), Some("↑1 ↓2".into()))
    );
    assert_eq!(words(0, Some((0, 4))), (None, Some("↓4".into())));
}

#[gpui_kit::test]
fn go_to_file_opens_the_picked_file_in_files(cx: &mut TestAppContext) {
    use crate::files::Content;
    let dir = tempfile::tempdir().unwrap();
    let path = repository(dir.path(), "engine");
    std::fs::create_dir_all(path.join("src/ui")).unwrap();
    std::fs::write(path.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(path.join("src/ui/app.rs"), "pub struct App;\n").unwrap();
    let git = Git::locate(None).unwrap();
    git.run(&git.command(["add", "--all"]).cwd(&path)).unwrap();
    let session = Session {
        tabs: vec![path.clone()],
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);
    cx.dispatch_action(commands::GoToFile);
    cx.run_until_parked();
    let state = workspace.read_with(cx, |w, _| {
        assert!(w.file_handle.is_open());
        w.file_picker().unwrap().clone()
    });
    state.update_in(cx, |state, window, cx| {
        state.set_query("ui/app", window, cx);
    });
    cx.run_until_parked();
    let value = state.read_with(cx, |state, _| state.highlighted().unwrap().value.clone());
    assert_eq!(value.as_ref(), "src/ui/app.rs");
    state.update(cx, |_, cx| {
        cx.emit(crate::ui::command::CommandEvent::Confirm(value));
    });
    cx.run_until_parked();
    let files = workspace.read_with(cx, |w, _| {
        assert!(w.file_picker().is_none());
        assert_eq!(w.section(), Section::Files);
        w.files_view().unwrap()
    });
    files.read_with(cx, |files, _| {
        assert_eq!(
            files.selected(),
            Some(&std::path::PathBuf::from("src/ui/app.rs"))
        );
        match files.content() {
            Some(Content::Text { lines, .. }) => {
                assert_eq!(lines.as_slice(), ["pub struct App;"]);
            }
            _ => panic!("shows the text"),
        }
    });
}

#[gpui_kit::test]
fn reviews_a_conflict_resolution_against_gits_merge(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = repository(dir.path(), "engine");
    let git = |args: &[&str]| {
        let git = Git::locate(None).unwrap();
        let mut full = vec!["-c", "user.name=Ada", "-c", "user.email=ada@example.com"];
        full.extend_from_slice(args);
        git.run_unchecked(&git.command(full).cwd(&path)).unwrap()
    };
    let write = |text: &str| std::fs::write(path.join("app.rs"), text).unwrap();
    write("start\n");
    git(&["add", "."]);
    git(&["commit", "-qm", "Start"]);
    let session = Session {
        tabs: vec![path.clone()],
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);

    // Nothing paused: says why.
    cx.dispatch_action(commands::ReviewResolution);
    cx.run_until_parked();
    workspace.read_with(cx, |w, _| assert!(w.message.is_some()));

    git(&["switch", "-qc", "feature"]);
    write("feature\n");
    git(&["commit", "-qam", "Feature"]);
    git(&["switch", "-q", "-"]);
    write("main\n");
    git(&["commit", "-qam", "Main"]);
    assert!(!git(&["merge", "-q", "feature"]).status.success());
    if Git::locate(None).unwrap().version() < bonsai_git::GitVersion::new(2, 33, 0) {
        return;
    }
    write("both\n");
    cx.dispatch_action(commands::ReviewResolution);
    cx.run_until_parked();
    workspace.read_with(cx, |w, cx| {
        assert_eq!(w.section(), Section::Changes);
        let diff = w.tabs[w.active].diff.read(cx);
        assert!(matches!(
            diff.target(),
            Some(bonsai_git::DiffTarget::WorkTreeSince { paths, .. }) if paths.is_empty()
        ));
    });

    // Done: the review goes.
    git(&["add", "app.rs"]);
    assert!(git(&["commit", "-q", "--no-edit"]).status.success());
    let model = workspace.read_with(cx, |w, _| w.active_model().unwrap().clone());
    model.update(cx, crate::repository::RepositoryModel::refresh);
    cx.run_until_parked();
    workspace.read_with(cx, |w, cx| {
        assert_eq!(w.tabs[w.active].diff.read(cx).target(), None);
    });
}

#[gpui_kit::test]
fn brings_back_work_a_reset_threw_away_from_local_history(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "mill");
    let git = Git::locate(None).unwrap();
    let run = |args: &[&str]| {
        git.run(&git.command(args.iter().copied()).cwd(&root))
            .unwrap();
    };
    std::fs::write(root.join("notes.md"), "first\n").unwrap();
    run(&["add", "."]);
    run(&[
        "-c",
        "user.name=Ada",
        "-c",
        "user.email=ada@example.com",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-qm",
        "Start",
    ]);
    std::fs::write(root.join("notes.md"), "an hour of work\n").unwrap();
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(commands::LocalHistory);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.local_history_dialog().cloned().unwrap()
    });
    assert!(dialog.read_with(cx, |dialog, _| dialog.snapshots().is_empty()));
    dialog.update(cx, super::LocalHistoryDialog::snapshot_now);
    cx.run_until_parked();
    dialog.read_with(cx, |dialog, _| {
        assert_eq!(dialog.snapshots().len(), 1);
        assert_eq!(dialog.files().len(), 1);
        assert_eq!(dialog.files()[0].path, "notes.md");
    });

    // Gone in Terminal, back from local history.
    run(&["reset", "-q", "--hard"]);
    dialog.update(cx, |dialog, cx| dialog.restore(vec!["notes.md".into()], cx));
    cx.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(root.join("notes.md")).unwrap(),
        "an hour of work\n"
    );
    // Undo puts back what was there before the restore.
    let model = workspace.read_with(cx, |workspace, _| {
        workspace.active_model().cloned().unwrap()
    });
    model.update(cx, crate::repository::RepositoryModel::undo);
    cx.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(root.join("notes.md")).unwrap(),
        "first\n"
    );
}

#[gpui_kit::test]
fn learns_resolutions_from_past_merges_and_turns_rerere_on(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "mill");
    let git = Git::locate(None).unwrap();
    let run = |args: &[&str]| {
        let mut all = vec![
            "-c",
            "user.name=Ada",
            "-c",
            "user.email=ada@example.com",
            "-c",
            "commit.gpgsign=false",
        ];
        all.extend_from_slice(args);
        let _ = git.run_unchecked(&git.command(all).cwd(&root)).unwrap();
    };
    std::fs::write(root.join("notes.md"), "base\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-qm", "Start"]);
    run(&["switch", "-qc", "topic"]);
    std::fs::write(root.join("notes.md"), "topic\n").unwrap();
    run(&["commit", "-qam", "Topic"]);
    run(&["switch", "-q", "-"]);
    std::fs::write(root.join("notes.md"), "main\n").unwrap();
    run(&["commit", "-qam", "Main"]);
    run(&["merge", "-q", "topic"]);
    std::fs::write(root.join("notes.md"), "both\n").unwrap();
    run(&["commit", "-qam", "Merge topic"]);
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(commands::LearnResolutions);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.learn_resolutions_dialog().cloned().unwrap()
    });
    dialog.update(cx, super::LearnResolutionsDialog::start);
    cx.run_until_parked();
    let learned = dialog.read_with(cx, |dialog, _| dialog.finished().cloned().unwrap());
    assert_eq!(learned.learned, 1);
    assert_eq!(learned.conflicted, 1);
    assert!(
        super::learn_resolutions::summary(&learned).starts_with(
            "Git now remembers 1 new resolution from 1 merge, out of 1 merge looked at."
        )
    );
    let model = workspace.read_with(cx, |workspace, _| {
        workspace.active_model().cloned().unwrap()
    });
    assert!(model.read_with(cx, |model, _| model.repository().rerere_enabled()));
}

#[gpui_kit::test]
fn turns_on_readable_diffs_for_property_lists(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "mill");
    std::fs::write(root.join("Info.plist"), b"bplist00\x00\x01").unwrap();
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(commands::ReadableDiffs);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.readable_diffs_dialog().cloned().unwrap()
    });
    dialog.read_with(cx, |dialog, _| {
        assert_eq!(dialog.states().len(), bonsai_git::READABLE_KINDS.len());
        assert!(dialog.states().iter().all(|state| !state.on));
    });
    dialog.update(cx, |dialog, cx| dialog.set("plist", true, cx));
    cx.run_until_parked();
    dialog.read_with(cx, |dialog, _| {
        assert!(
            dialog
                .states()
                .iter()
                .any(|state| state.kind.id == "plist" && state.on)
        );
    });
    let model = workspace.read_with(cx, |workspace, _| {
        workspace.active_model().cloned().unwrap()
    });
    let converters = model.read_with(cx, |model, _| {
        model
            .repository()
            .text_converters(&["Info.plist".into()])
            .unwrap()
    });
    assert_eq!(
        converters,
        vec![("Info.plist".into(), "bonsai-plist".to_owned())]
    );
}

#[gpui_kit::test]
fn forecasts_which_branches_conflict(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "mill");
    let git = Git::locate(None).unwrap();
    let run = |args: &[&str]| {
        let mut full = vec![
            "-c",
            "user.name=Ada",
            "-c",
            "user.email=ada@example.com",
            "-c",
            "commit.gpgsign=false",
        ];
        full.extend_from_slice(args);
        git.run(&git.command(full).cwd(&root)).unwrap();
    };
    std::fs::write(root.join("a.txt"), "base\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-qm", "Start"]);
    for side in ["left", "right"] {
        run(&["switch", "-qc", side, "main"]);
        std::fs::write(root.join("a.txt"), format!("{side}\n")).unwrap();
        run(&["commit", "-qam", side]);
    }
    run(&["switch", "-q", "main"]);
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(commands::ConflictForecast);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.conflict_forecast_dialog().cloned().unwrap()
    });
    dialog.read_with(cx, |dialog, _| {
        let forecast = dialog.forecast().unwrap();
        assert_eq!(forecast.trunk, "refs/heads/main");
        assert_eq!(forecast.branches.len(), 2);
        assert!(
            forecast
                .branches
                .iter()
                .all(|branch| branch.onto_trunk == bonsai_git::Forecast::Clean)
        );
        assert_eq!(forecast.pairs.len(), 1);
        assert_eq!(forecast.pairs[0].files, vec!["a.txt".to_owned()]);
    });
    // Compare closes the forecast and opens the two branches.
    dialog.update(cx, |_, cx| {
        cx.emit(super::ConflictForecastEvent::Compare {
            base: "main".into(),
            head: "left".into(),
        });
    });
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, cx| {
        assert!(workspace.conflict_forecast_dialog().is_none());
        assert_eq!(workspace.section(), Section::Compare);
        let compare = workspace.compare_view().unwrap();
        let compare = compare.read(cx);
        assert_eq!(compare.base(), Some("main"));
        assert_eq!(compare.head(), Some("left"));
    });
}

#[gpui_kit::test]
fn adds_and_removes_export_rules(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "mill");
    let git = Git::locate(None).unwrap();
    std::fs::create_dir_all(root.join(".github")).unwrap();
    std::fs::write(root.join(".github/ci.yml"), "on: push\n").unwrap();
    std::fs::write(root.join("README.md"), "hi\n").unwrap();
    git.run(&git.command(["add", "."]).cwd(&root)).unwrap();
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(commands::ExportRules);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.export_rules_dialog().cloned().unwrap()
    });
    dialog.read_with(cx, |dialog, _| {
        let rules = dialog.rules().unwrap();
        assert_eq!(rules.suggestions, vec![".github"]);
        assert_eq!(rules.files, 2);
    });
    dialog.update(cx, |dialog, cx| {
        dialog.add("/.github".into(), bonsai_git::ExportRuleKind::LeaveOut, cx);
    });
    cx.run_until_parked();
    let rule = dialog.read_with(cx, |dialog, _| {
        let rules = dialog.rules().unwrap();
        assert_eq!(rules.left_out, vec![".github/ci.yml"]);
        assert_eq!(rules.suggestions.len(), 0);
        rules.rules[0].clone()
    });
    assert_eq!(
        std::fs::read_to_string(root.join(".gitattributes")).unwrap(),
        "/.github export-ignore\n"
    );
    dialog.update(cx, |dialog, cx| dialog.remove(rule, cx));
    cx.run_until_parked();
    dialog.read_with(cx, |dialog, _| {
        assert_eq!(dialog.rules().unwrap().rules.len(), 0);
    });
}

#[gpui_kit::test]
fn gets_a_shallow_clone_ready_to_work_offline(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let origin = repository(dir.path(), "origin");
    let git = Git::locate(None).unwrap();
    let run = |cwd: &std::path::Path, args: &[&str]| {
        let mut full = vec!["-c", "user.name=Ada", "-c", "user.email=ada@example.com"];
        full.extend_from_slice(args);
        git.run(&git.command(full).cwd(cwd)).unwrap();
    };
    for text in ["one", "two", "three"] {
        std::fs::write(origin.join("a.txt"), text).unwrap();
        run(&origin, &["add", "."]);
        run(&origin, &["commit", "-qm", text]);
    }
    let url = format!("file://{}", origin.display());
    run(dir.path(), &["clone", "-q", "--depth=1", &url, "clone"]);
    let root = dir.path().join("clone");
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(commands::PrepareOffline);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.offline_dialog().cloned().unwrap()
    });
    dialog.read_with(cx, |dialog, _| {
        let readiness = dialog.readiness().unwrap();
        assert!(readiness.shallow);
        assert!(!readiness.ready());
        let plan = dialog.plan();
        assert!(plan.fetch && plan.full_history, "{plan:?}");
    });
    dialog.update(cx, super::OfflineDialog::download);
    cx.run_until_parked();
    dialog.read_with(cx, |dialog, _| {
        let readiness = dialog.readiness().unwrap();
        assert!(!readiness.shallow);
        assert!(readiness.ready());
        assert!(readiness.last_fetch.is_some());
        assert!(!dialog.plan().full_history);
    });
    let log = git
        .run(&git.command(["rev-list", "--count", "HEAD"]).cwd(&root))
        .unwrap();
    assert_eq!(log.stdout_lossy().trim(), "3");
}

#[gpui_kit::test]
fn tests_every_commit_of_a_branch(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "mill");
    let git = Git::locate(None).unwrap();
    let run = |args: &[&str]| {
        let mut full = vec!["-c", "user.name=Ada", "-c", "user.email=ada@example.com"];
        full.extend_from_slice(args);
        git.run(&git.command(full).cwd(&root)).unwrap();
    };
    let commit = |status: &str, message: &str| {
        std::fs::write(root.join("status"), status).unwrap();
        std::fs::write(root.join("notes"), message).unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", message]);
    };
    commit("0", "Start");
    run(&["switch", "-qc", "feature"]);
    commit("0", "Works");
    commit("1", "Breaks");
    commit("0", "Fixed");
    let data = tempfile::tempdir().unwrap();
    // The test copy goes in Bonsai's cache, here a scratch folder.
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(commands::TestCommits);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.test_commits_dialog().cloned().unwrap()
    });
    // No upstream or remote: nothing to test against yet.
    dialog.read_with(cx, |dialog, _| assert_eq!(dialog.commits().len(), 0));
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.set_base("main", window, cx);
        dialog.set_command("exit $(cat status)", window, cx);
    });
    cx.run_until_parked();
    dialog.read_with(cx, |dialog, _| {
        let summaries: Vec<&str> = dialog
            .commits()
            .iter()
            .map(|c| c.summary.as_str())
            .collect();
        assert_eq!(summaries, ["Works", "Breaks", "Fixed"]);
    });
    dialog.update(cx, |dialog, cx| {
        dialog.set_stop_at_failure(false, cx);
        dialog.set_worktree_root(data.path().to_path_buf());
        dialog.run(false, cx);
    });
    cx.run_until_parked();
    dialog.read_with(cx, |dialog, _| {
        assert!(!dialog.is_running());
        let outcomes: Vec<Option<bonsai_git::TestOutcome>> = dialog
            .rows()
            .iter()
            .map(|row| match row {
                super::RowState::Done(result) => Some(result.outcome),
                _ => None,
            })
            .collect();
        assert_eq!(
            outcomes,
            [
                Some(bonsai_git::TestOutcome::Passed),
                Some(bonsai_git::TestOutcome::Failed(Some(1))),
                Some(bonsai_git::TestOutcome::Passed)
            ]
        );
    });
    // The repository's own checkout didn't move.
    let branch = git
        .run(&git.command(["branch", "--show-current"]).cwd(&root))
        .unwrap();
    assert_eq!(branch.stdout_lossy().trim(), "feature");
}

#[gpui_kit::test]
fn removes_commits_a_branch_has_twice(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "mill");
    let git = Git::locate(None).unwrap();
    let run = |args: &[&str]| {
        git.run(&git.command(args).cwd(&root))
            .unwrap()
            .stdout_lossy()
            .trim()
            .to_owned()
    };
    for (key, value) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(&["config", key, value]);
    }
    let commit = |file: &str, message: &str| {
        std::fs::write(root.join(file), message).unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", message]);
    };
    commit("start", "Start");
    run(&["switch", "-qc", "feature"]);
    commit("a", "Add a");
    run(&["branch", "old"]);
    run(&["switch", "-q", "main"]);
    commit("main", "Move main on");
    run(&["switch", "-q", "feature"]);
    run(&["rebase", "-q", "main"]);
    let rebased = run(&["rev-parse", "HEAD"]);
    run(&["merge", "-q", "--no-edit", "old"]);

    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();
    cx.dispatch_action(commands::FindDuplicates);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.duplicates_dialog().cloned().unwrap()
    });
    dialog.read_with(cx, |dialog, _| {
        let found = dialog.found().expect("checked");
        assert_eq!(found.groups.len(), 1);
        assert!(matches!(
            found.fix,
            bonsai_git::DuplicateFix::DropMerge { .. }
        ));
    });
    dialog.update(cx, super::DuplicatesDialog::remove);
    cx.run_until_parked();
    assert_eq!(run(&["rev-parse", "HEAD"]), rebased);
    dialog.read_with(cx, |dialog, _| {
        assert_eq!(dialog.message(), None);
        assert_eq!(dialog.found().map(|found| found.groups.len()), Some(0));
    });
}

#[gpui_kit::test]
fn clones_by_copying_from_a_clone_already_here(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let git = Git::locate(None).unwrap();
    let run = |cwd: &std::path::Path, args: &[&str]| {
        git.run(&git.command(args).cwd(cwd)).unwrap();
    };
    let source = dir.path().join("source");
    std::fs::create_dir(&source).unwrap();
    run(&source, &["init", "-q", "-b", "main"]);
    std::fs::write(source.join("README.md"), "hi").unwrap();
    run(&source, &["add", "."]);
    run(
        &source,
        &[
            "-c",
            "user.name=B",
            "-c",
            "user.email=b@example.com",
            "commit",
            "-qm",
            "first",
        ],
    );
    let url = format!("file://{}", source.display());
    let first = dir.path().join("first");
    run(dir.path(), &["clone", "-q", &url, "first"]);
    let parent = dir.path().join("clones");
    std::fs::create_dir(&parent).unwrap();
    let session = Session {
        clone_parent: Some(parent.clone()),
        ..Session::default()
    };
    let (workspace, cx) = setup(cx, session, None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&first), cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(commands::CloneRepository);
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.clone_dialog().cloned().unwrap()
    });
    cx.update(|window, cx| dialog.update(cx, |dialog, cx| dialog.set_url(&url, window, cx)));
    cx.run_until_parked();
    let found = dialog.read_with(cx, |dialog, _| {
        dialog.local_copy().map(std::path::Path::to_path_buf)
    });
    assert_eq!(
        found.map(|path| path.canonicalize().unwrap()),
        Some(first.canonicalize().unwrap())
    );
    dialog.update(cx, super::clone::CloneDialog::start);
    for _ in 0..200 {
        cx.run_until_parked();
        if workspace.read_with(cx, |workspace, _| workspace.tab_titles().len()) == 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let clone = parent.join("source");
    assert!(clone.join("README.md").exists());
    // It doesn't depend on the other clone.
    assert!(!clone.join(".git/objects/info/alternates").exists());

    // A partial clone lacks files its history names, so it isn't offered.
    for copy in [&first, &clone] {
        run(copy, &["config", "extensions.partialClone", "origin"]);
    }
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.show_clone(None, window, cx);
    });
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.clone_dialog().cloned().unwrap()
    });
    cx.update(|window, cx| dialog.update(cx, |dialog, cx| dialog.set_url(&url, window, cx)));
    cx.run_until_parked();
    assert!(dialog.read_with(cx, |dialog, _| dialog.local_copy().is_none()));
}

#[gpui_kit::test]
fn copies_in_objects_a_shared_clone_borrows(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let git = Git::locate(None).unwrap();
    let run = |cwd: &std::path::Path, args: &[&str]| {
        git.run(&git.command(args).cwd(cwd)).unwrap();
    };
    let source = dir.path().join("source");
    std::fs::create_dir(&source).unwrap();
    run(&source, &["init", "-q", "-b", "main"]);
    std::fs::write(source.join("README.md"), "hi").unwrap();
    run(&source, &["add", "."]);
    run(
        &source,
        &[
            "-c",
            "user.name=B",
            "-c",
            "user.email=b@example.com",
            "commit",
            "-qm",
            "first",
        ],
    );
    run(dir.path(), &["clone", "-q", "--shared", "source", "shared"]);
    let shared = dir.path().join("shared");
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&shared), cx);
    });
    cx.run_until_parked();
    cx.dispatch_action(commands::OptimizeRepository);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.optimize_dialog().cloned().unwrap()
    });
    dialog.read_with(cx, |dialog, _| assert_eq!(dialog.borrowed().len(), 1));
    dialog.update(cx, super::optimize::OptimizeDialog::copy_borrowed);
    cx.run_until_parked();
    dialog.read_with(cx, |dialog, _| assert_eq!(dialog.borrowed().len(), 0));
    std::fs::remove_dir_all(&source).unwrap();
    run(&shared, &["fsck", "--no-progress"]);
}

#[gpui_kit::test]
fn reviews_the_upstream_since_you_last_looked(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let git = Git::locate(None).unwrap();
    let run = |cwd: &std::path::Path, args: &[&str]| {
        let mut full = vec![
            "-c",
            "user.name=Ada",
            "-c",
            "user.email=ada@example.com",
            "-c",
            "commit.gpgsign=false",
        ];
        full.extend(args);
        git.run(&git.command(full).cwd(cwd)).unwrap();
    };
    let theirs = dir.path().join("theirs");
    std::fs::create_dir(&theirs).unwrap();
    run(&theirs, &["init", "-q", "-b", "main"]);
    let lines: String = (0..20)
        .map(|n| ["line ", &n.to_string(), "\n"].concat())
        .collect();
    std::fs::write(theirs.join("mill.txt"), &lines).unwrap();
    run(&theirs, &["add", "."]);
    run(&theirs, &["commit", "-qm", "Start the mill"]);
    run(
        dir.path(),
        &["clone", "-q", "--bare", "theirs", "server.git"],
    );
    run(&theirs, &["remote", "add", "origin", "../server.git"]);
    run(&theirs, &["switch", "-q", "-c", "feature"]);
    std::fs::write(theirs.join("mill.txt"), lines.replace("line 3", "sift")).unwrap();
    run(&theirs, &["commit", "-qam", "Sift the flour"]);
    run(&theirs, &["push", "-q", "origin", "feature"]);
    run(
        dir.path(),
        &["clone", "-q", "-b", "feature", "server.git", "mine"],
    );
    let mine = dir.path().join("mine");
    let first = git
        .run(&git.command(["rev-parse", "origin/feature"]).cwd(&mine))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned();
    // They amend and force push; I fetch.
    std::fs::write(
        theirs.join("mill.txt"),
        lines.replace("line 3", "sift finely"),
    )
    .unwrap();
    run(&theirs, &["commit", "-qa", "--amend", "--no-edit"]);
    run(&theirs, &["push", "-q", "-f", "origin", "feature"]);
    run(&mine, &["fetch", "-q"]);

    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&mine), cx);
    });
    cx.run_until_parked();
    cx.dispatch_action(commands::ReviewSinceLastLook);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.branch_versions_dialog().cloned().unwrap()
    });
    dialog.read_with(cx, |dialog, _| {
        assert_eq!(dialog.remote_branch(), Some("origin/feature"));
        assert_eq!(dialog.versions().len(), 1);
        assert_eq!(dialog.versions()[0].label, "Before the fetch");
        assert_eq!(dialog.versions()[0].oid.as_str(), first);
        let commits = dialog.commits();
        assert_eq!(commits.len(), 1, "{commits:?}");
        assert_eq!(commits[0].change, bonsai_git::VersionChange::Changed);
        assert!(
            commits[0].interdiff.contains("+sift finely"),
            "{}",
            commits[0].interdiff
        );
    });
    dialog.update(cx, super::branch_versions::BranchVersionsDialog::done);
    cx.run_until_parked();
    let repository = Repository::open(&git, &mine).unwrap();
    let tip = git
        .run(&git.command(["rev-parse", "origin/feature"]).cwd(&mine))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned();
    assert_eq!(
        repository
            .last_looked("origin/feature")
            .map(|(oid, _)| oid.as_str().to_owned()),
        Some(tip)
    );
    assert!(workspace.read_with(cx, |workspace, _| {
        workspace.branch_versions_dialog().is_none()
    }));

    // Nothing new until the next fetch changes it.
    cx.dispatch_action(commands::ReviewSinceLastLook);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.branch_versions_dialog().cloned().unwrap()
    });
    dialog.read_with(cx, |dialog, _| {
        assert!(dialog.nothing_new());
        assert_eq!(dialog.commits(), []);
    });
}

#[gpui_kit::test]
fn runs_a_git_alias_from_the_palette_and_shows_its_output(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "mill");
    let git = Git::locate(None).unwrap();
    let run = |args: &[&str]| {
        let mut full = vec![
            "-c",
            "user.name=Ada",
            "-c",
            "user.email=ada@example.com",
            "-c",
            "commit.gpgsign=false",
        ];
        full.extend(args);
        git.run(&git.command(full).cwd(&root)).unwrap();
    };
    std::fs::write(root.join("mill.txt"), "grind\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "Start the mill"]);
    run(&["config", "alias.last", "log -1 --format=%s"]);
    run(&["config", "alias.fail", "!echo broke >&2; exit 4"]);
    run(&["config", "alias.bad.name", "status"]);
    // Git runs its own log, never this.
    run(&["config", "alias.log", "log --oneline"]);
    run(&["config", "alias.nap", "!sleep 30"]);
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(commands::ShowCommandPalette);
    cx.run_until_parked();
    let names: Vec<String> = workspace.read_with(cx, |workspace, _| {
        workspace
            .palette_aliases
            .iter()
            .map(|(name, _)| name.clone())
            .collect()
    });
    assert_eq!(names, ["fail", "last", "nap"]);

    let finished = |cx: &mut gpui_kit::VisualTestContext, name: &str| {
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.show_run_alias(name, window, cx);
        });
        let dialog = workspace.read_with(cx, |workspace, _| {
            workspace.run_alias_dialog().cloned().unwrap()
        });
        dialog.update(cx, super::RunAliasDialog::start);
        for _ in 0..300 {
            cx.run_until_parked();
            if dialog.read_with(cx, |dialog, _| dialog.finished().is_some()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        dialog.read_with(cx, |dialog, _| dialog.finished().cloned().unwrap())
    };
    let last = finished(cx, "last");
    assert!(last.success, "{last:?}");
    assert_eq!(last.output.trim(), "Start the mill");
    let fail = finished(cx, "fail");
    assert!(!fail.success);
    assert_eq!(fail.code, Some(4));
    assert!(fail.output.contains("broke"), "{fail:?}");

    // Stop ends it, and what it started, right away.
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.show_run_alias("nap", window, cx);
    });
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.run_alias_dialog().cloned().unwrap()
    });
    dialog.update(cx, super::RunAliasDialog::start);
    std::thread::sleep(std::time::Duration::from_millis(300));
    let started = std::time::Instant::now();
    dialog.update(cx, super::RunAliasDialog::stop);
    for _ in 0..300 {
        cx.run_until_parked();
        if !dialog.read_with(cx, |dialog, _| dialog.running()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    let failed = dialog.read_with(cx, |dialog, _| dialog.failed().map(str::to_owned));
    assert_eq!(failed.as_deref(), Some("Stopped \u{201c}git nap\u{201d}."));
}

#[cfg(unix)]
#[gpui_kit::test]
fn checks_hooks_by_trying_them(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let root = repository(dir.path(), "mill");
    let hooks = root.join(".git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    for (name, text) in [
        ("pre-commit", "#!/bin/sh\necho checked\n"),
        (
            "commit-msg",
            "#!/bin/sh\necho no-such-tool-here >&2\nexit 127\n",
        ),
    ] {
        let path = hooks.join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let (workspace, cx) = setup(cx, Session::default(), None);
    workspace.update(cx, |workspace, cx| {
        workspace.open_paths(std::slice::from_ref(&root), cx);
    });
    cx.run_until_parked();
    cx.dispatch_action(commands::CheckHooks);
    cx.run_until_parked();
    let dialog = workspace.read_with(cx, |workspace, _| {
        workspace.hook_doctor_dialog().cloned().unwrap()
    });
    let names: Vec<String> = dialog.read_with(cx, |dialog, _| {
        dialog
            .hooks()
            .iter()
            .map(|hook| hook.name.clone())
            .collect()
    });
    assert_eq!(names, ["commit-msg", "pre-commit"]);
    for hook in ["pre-commit", "commit-msg"] {
        dialog.update(cx, |dialog, cx| dialog.try_hook(hook, cx));
        for _ in 0..300 {
            cx.run_until_parked();
            if !dialog.read_with(cx, |dialog, _| dialog.trying()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    dialog.read_with(cx, |dialog, _| {
        let passed = dialog.trial("pre-commit").unwrap();
        assert!(passed.success);
        assert_eq!(passed.output.trim(), "checked");
        let failed = dialog.trial("commit-msg").unwrap();
        assert!(failed.missing_program(), "{failed:?}");
    });
}
