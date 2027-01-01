//! Temporary: what starting Xcode's Git directly saves in the app.
#![allow(missing_docs, clippy::all, clippy::pedantic)]
use std::{path::{Path, PathBuf}, process::Command, time::{Duration, Instant}};

use bonsai::repository::RepositoryModel;
use bonsai_git::{DiffOptions, DiffTarget, Git, Repository};
use gpui_kit::{AppContext as _, TestAppContext};

fn git(dir: &Path, args: &[&str]) {
    assert!(Command::new("git").args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com", "-c", "core.fsync=none"])
        .args(args).current_dir(dir).output().unwrap().status.success());
}

#[gpui_kit::test]
#[ignore = "measurement"]
fn git_start(cx: &mut TestAppContext) {
    let programs: Vec<PathBuf> = std::env::var("GITS").unwrap().split(',').map(PathBuf::from).collect();
    let rounds: usize = std::env::var("ROUNDS").map_or(40, |r| r.parse().unwrap());
    cx.update(bonsai::ui::theme::init);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("r");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.name", "Ada"]);
    git(&root, &["config", "user.email", "ada@example.com"]);
    for n in 0..500 {
        let dir = root.join(format!("d{}", n % 20));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("f{n}.txt")), format!("{n}\n").repeat(50)).unwrap();
    }
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "start"]);
    for n in 0..20 { git(&root, &["branch", &format!("b{n}")]); }
    std::fs::write(root.join("d1/f1.txt"), "edited\n").unwrap();

    let models: Vec<_> = programs.iter().map(|p| {
        let git = Git::locate(Some(p)).unwrap();
        let repository = Repository::open(&git, &root).unwrap();
        let model = cx.new(|cx| RepositoryModel::new(repository.clone(), false, cx));
        cx.run_until_parked();
        (repository, model)
    }).collect();
    let names = ["refresh", "stage until shown", "unstage until shown", "commit until shown", "one file's diff", "open repository and first snapshot"];
    let mut took = vec![vec![Vec::<Duration>::new(); programs.len()]; names.len()];
    for round in 0..rounds {
        for turn in 0..programs.len() {
            let which = (turn + round) % programs.len();
            let (repository, model) = &models[which];
            let mut note = |n: usize, s: Instant| took[n][which].push(s.elapsed());
            let s = Instant::now();
            model.update(cx, RepositoryModel::refresh);
            cx.run_until_parked();
            note(0, s);
            for (n, op) in [(1, 0), (2, 1), (1, 9), (3, 2)] {
                let s = Instant::now();
                model.update(cx, |model, cx| model.run("op", move |r: &Repository| {
                    let path = vec![PathBuf::from("d1/f1.txt")];
                    match op { 0 | 9 => r.stage(&path), 1 => r.unstage(&path), _ => {
                        r.git().run(&r.git().command(["commit", "-qm", "x"]).cwd(r.root())).map(|_| ())
                    } }
                }, cx));
                cx.run_until_parked();
                if op != 9 { note(n, s); }
            }
            std::fs::write(root.join("d1/f1.txt"), format!("edited {round} {which}\n")).unwrap();
            let s = Instant::now();
            repository.diff(&DiffTarget::Unstaged(vec!["d1/f1.txt".into()]), DiffOptions::default()).unwrap();
            note(4, s);
            let s = Instant::now();
            let git = Git::locate(Some(&programs[which])).unwrap();
            Repository::open(&git, &root).unwrap().snapshot().unwrap();
            note(5, s);
        }
    }
    for (name, took) in names.iter().zip(&mut took) {
        for (program, took) in programs.iter().zip(took) {
            took.sort();
            println!("MEASURE {name:<36} p50 {:>6.1} ms  p95 {:>6.1} ms  {}", took[took.len() / 2].as_secs_f64() * 1e3,
                took[took.len() * 95 / 100].as_secs_f64() * 1e3, program.display());
        }
    }
}
