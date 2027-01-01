use std::path::Path;

use bonsai_git::{ConfigScope, Git, NewSettingScope, Repository};

fn run(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn edits_the_exact_line_in_its_own_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    run(root, &["init", "-q", "-b", "main"]);
    run(root, &["config", "--add", "remote.o.fetch", "a"]);
    run(root, &["config", "--add", "remote.o.fetch", "b"]);
    std::fs::write(root.join("extra.cfg"), "[x]\n\ty = 2\n[core]\n\tflag\n").unwrap();
    run(root, &["config", "include.path", "../extra.cfg"]);

    let git = Git::locate(None).unwrap();
    let repository = Repository::open(&git, root).unwrap();
    let entries = repository.config_entries().unwrap();
    let fetch: Vec<_> = entries
        .iter()
        .filter(|e| e.key == "remote.o.fetch")
        .collect();
    assert_eq!(fetch.len(), 2);
    assert!(fetch[0].set_again && !fetch[1].set_again);
    assert_eq!(fetch[0].scope, ConfigScope::Local);

    // Changing one value of a list leaves the other.
    repository.change_config_entry(fetch[0], "a b").unwrap();
    assert_eq!(
        run(root, &["config", "--get-all", "remote.o.fetch"]),
        "a b\nb\n"
    );

    // A setting from an included file is changed in that file.
    let entries = repository.config_entries().unwrap();
    let y = entries.iter().find(|e| e.key == "x.y").unwrap();
    assert!(y.file.as_ref().unwrap().ends_with("extra.cfg"));
    repository.change_config_entry(y, "3").unwrap();
    assert!(
        std::fs::read_to_string(root.join("extra.cfg"))
            .unwrap()
            .contains("y = 3")
    );

    // A bare name line, the only one for its key.
    let flag = entries
        .iter()
        .find(|e| e.key == "core.flag")
        .unwrap()
        .clone();
    assert!(flag.editable(&entries));
    repository.remove_config_entry(&flag).unwrap();
    assert!(
        !std::fs::read_to_string(root.join("extra.cfg"))
            .unwrap()
            .contains("flag")
    );

    // A stale entry is refused rather than added again.
    assert!(repository.change_config_entry(&flag, "x").is_err());

    let entries = repository.config_entries().unwrap();
    let b = entries
        .iter()
        .find(|e| e.value.as_deref() == Some("b"))
        .unwrap();
    repository.remove_config_entry(b).unwrap();
    assert_eq!(
        run(root, &["config", "--get-all", "remote.o.fetch"]),
        "a b\n"
    );

    repository
        .add_config_entry(NewSettingScope::Local, "alias.st", "status")
        .unwrap();
    assert_eq!(run(root, &["config", "alias.st"]), "status\n");
    assert!(
        repository
            .add_config_entry(NewSettingScope::Local, "nodot", "x")
            .is_err()
    );
}

#[derive(Default)]
struct Recorder(std::sync::Mutex<Vec<bonsai_git::CommandRecord>>);

impl bonsai_git::CommandLog for Recorder {
    fn record(&self, record: &bonsai_git::CommandRecord) {
        self.0.lock().unwrap().push(record.clone());
    }
}

#[test]
fn keeps_values_out_of_the_activity_log() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    run(root, &["init", "-q", "-b", "main"]);
    run(
        root,
        &["config", "http.extraheader", "-Authorization: Bearer abc"],
    );
    let log = std::sync::Arc::new(Recorder::default());
    let git = Git::locate(None).unwrap().with_log(log.clone());
    let repository = Repository::open(&git, root).unwrap();
    let entries = repository.config_entries().unwrap();
    let header = entries
        .iter()
        .find(|e| e.key == "http.extraheader")
        .unwrap();
    repository.change_config_entry(header, "--tok=abc").unwrap();
    repository
        .add_config_entry(NewSettingScope::Local, "x.y", "-secret")
        .unwrap();
    let records = log.0.lock().unwrap();
    assert!(!records.is_empty());
    for record in records.iter() {
        let text = format!("{:?} {}", record.args, record.stdout);
        assert!(!text.contains("abc") && !text.contains("secret"), "{text}");
    }
}
