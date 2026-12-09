//! Converting files' line endings.

use std::path::PathBuf;

use bonsai_git::{Git, LineEndings, Repository, line_endings_of_file};

#[test]
fn converts_text_files_and_leaves_binaries_alone() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("app");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    let write = |path: &str, bytes: &[u8]| std::fs::write(root.join(path), bytes).unwrap();
    write("notes.txt", b"one\r\ntwo\r\n");
    write("mixed.txt", b"one\r\ntwo\n");
    write("image.bin", b"\0\r\n");
    write("lf.txt", b"one\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(
            root.join("notes.txt"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    let paths = ["notes.txt", "mixed.txt", "image.bin", "lf.txt", "missing"].map(PathBuf::from);
    assert_eq!(
        repository
            .set_line_endings(&paths[..4], LineEndings::Lf)
            .unwrap(),
        2
    );
    let read = |path: &str| std::fs::read(root.join(path)).unwrap();
    assert_eq!(read("notes.txt"), b"one\ntwo\n");
    assert_eq!(read("mixed.txt"), b"one\ntwo\n");
    assert_eq!(read("image.bin"), b"\0\r\n");
    assert_eq!(
        line_endings_of_file(&root.join("lf.txt")),
        Some(LineEndings::Lf)
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(root.join("notes.txt"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755, "keeps its permissions");
    }
    assert_eq!(
        repository
            .set_line_endings(&paths[..1], LineEndings::Crlf)
            .unwrap(),
        1
    );
    assert_eq!(read("notes.txt"), b"one\r\ntwo\r\n");
    assert!(
        repository
            .set_line_endings(&paths[4..], LineEndings::Lf)
            .is_err()
    );
    assert!(
        repository
            .set_line_endings(&paths[..1], LineEndings::Mixed)
            .is_err()
    );
}
