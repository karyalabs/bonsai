//! Locking files on a Git LFS server, against a small fake one.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use bonsai_git::{Git, Repository, parse_lfs_locks};

#[test]
fn reads_locks_json() {
    let locks = parse_lfs_locks(
        r#"[{"id":"9","path":"b.psd","owner":{"name":"Bo"},"locked_at":"2026-12-02T10:00:00Z"},{"id":"7","path":"a.psd","locked_at":"2026-12-01T10:00:00Z"}]"#,
    )
    .unwrap();
    let paths: Vec<(&str, &str, &str)> = locks
        .iter()
        .map(|l| (l.id.as_str(), l.path.as_str(), l.owner.as_str()))
        .collect();
    assert_eq!(paths, [("7", "a.psd", ""), ("9", "b.psd", "Bo")]);
    assert!(parse_lfs_locks("not json").is_err());
}

/// Serves the LFS locking API from memory, recording each request line.
fn serve(locks: Arc<Mutex<Vec<(String, String)>>>, log: Arc<Mutex<Vec<String>>>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let mut length = 0;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header.trim().is_empty() {
                    break;
                }
                if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let body = String::from_utf8(body).unwrap();
            let line = request.trim().to_owned();
            log.lock().unwrap().push(line.clone());
            let lock_json = |id: &str, path: &str| {
                format!(
                    r#"{{"id":"{id}","path":"{path}","owner":{{"name":"Ada"}},"locked_at":"2026-12-02T10:00:00Z"}}"#
                )
            };
            let reply = if line.starts_with("GET /locks") {
                let all = locks.lock().unwrap();
                let items: Vec<String> = all.iter().map(|(id, path)| lock_json(id, path)).collect();
                format!(r#"{{"locks":[{}]}}"#, items.join(","))
            } else if let Some(rest) = line.strip_prefix("POST /locks/") {
                let id = rest.split('/').next().unwrap().to_owned();
                let mut all = locks.lock().unwrap();
                let index = all.iter().position(|(i, _)| *i == id).unwrap();
                let (id, path) = all.remove(index);
                format!(r#"{{"lock":{}}}"#, lock_json(&id, &path))
            } else {
                let path = body
                    .split(r#""path":""#)
                    .nth(1)
                    .unwrap()
                    .split('"')
                    .next()
                    .unwrap()
                    .to_owned();
                let mut all = locks.lock().unwrap();
                let id = (all.len() + 7).to_string();
                all.push((id.clone(), path.clone()));
                format!(r#"{{"lock":{}}}"#, lock_json(&id, &path))
            };
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.git-lfs+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
        }
    });
    port
}

#[test]
fn locks_lists_and_unlocks_files() {
    let git = Git::locate(None)
        .unwrap()
        .with_env("NO_PROXY", "127.0.0.1")
        .with_env("no_proxy", "127.0.0.1")
        .with_env("GIT_CONFIG_GLOBAL", "/dev/null")
        .with_env("GIT_CONFIG_NOSYSTEM", "1");
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
    if repository.lfs_version().is_none() {
        eprintln!("Git LFS isn't installed; skipping");
        return;
    }
    let locks = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::new(Mutex::new(Vec::new()));
    let port = serve(locks, log.clone());
    repository
        .set_local_config("lfs.url", Some(&format!("http://127.0.0.1:{port}/")))
        .unwrap();

    assert_eq!(repository.lfs_locks().unwrap(), []);
    repository.lfs_lock("art/cover.psd").unwrap();
    let held = repository.lfs_locks().unwrap();
    let paths: Vec<(&str, &str)> = held
        .iter()
        .map(|l| (l.path.as_str(), l.owner.as_str()))
        .collect();
    assert_eq!(paths, [("art/cover.psd", "Ada")]);

    repository.lfs_unlock(&held[0], true).unwrap();
    assert_eq!(repository.lfs_locks().unwrap(), []);
    assert!(
        log.lock()
            .unwrap()
            .iter()
            .any(|line| line.starts_with(&format!("POST /locks/{}/unlock", held[0].id)))
    );
}
