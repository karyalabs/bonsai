//! Installing a downloaded update on macOS: check the disk image against
//! its manifest, copy the app out of it, check the copy's signature, and
//! swap it in for the running app once Bonsai quits.
//!
//! Nothing here trusts the download alone. The disk image must match the
//! manifest's size and SHA-256, and the app inside must carry a valid
//! Developer ID signature that Gatekeeper accepts, from the same team as
//! the running Bonsai, with Bonsai's bundle identifier and the version the
//! manifest names.

use std::{
    io::Read as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use sha2::{Digest as _, Sha256};

use super::release::Manifest;

/// The `.app` bundle the running Bonsai was launched from, or `None` for a
/// build run straight from Cargo.
#[must_use]
pub fn running_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe = exe.canonicalize().unwrap_or(exe);
    bundle_of(&exe)
}

fn bundle_of(exe: &Path) -> Option<PathBuf> {
    exe.ancestors()
        .find(|p| {
            p.extension().is_some_and(|e| e == "app")
                && p.join("Contents/Info.plist").exists()
                && exe.starts_with(p.join("Contents/MacOS"))
        })
        .map(Path::to_path_buf)
}

/// Why an update can't install in place, if it can't. Bonsai then offers
/// the download page instead.
#[must_use]
pub fn in_place_blocker(bundle: Option<&Path>) -> Option<String> {
    if !cfg!(target_os = "macos") {
        return Some("Updates install themselves on macOS only.".to_owned());
    }
    let Some(bundle) = bundle else {
        return Some("This copy of Bonsai isn't an installed app.".to_owned());
    };
    if bundle.starts_with("/Volumes/") {
        return Some(
            "Bonsai is running from its disk image. Drag it to Applications first.".to_owned(),
        );
    }
    // App Translocation runs quarantined apps from a random read-only path.
    if bundle.to_string_lossy().contains("/AppTranslocation/") {
        return Some(
            "macOS is running Bonsai from a temporary location. Move it to Applications and open it again."
                .to_owned(),
        );
    }
    let parent = bundle.parent()?;
    if !is_writable(parent) {
        return Some(format!(
            "Bonsai can't replace itself in {}, which needs an administrator.",
            parent.display()
        ));
    }
    None
}

fn is_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".bonsai-update-probe-{}", std::process::id()));
    match std::fs::File::create(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(probe);
            true
        }
        Err(_) => false,
    }
}

/// Where updates download and unpack: `<data dir>/Updates`.
#[must_use]
pub fn updates_dir() -> PathBuf {
    crate::session::data_dir().join("Updates")
}

/// The SHA-256 of a file, lowercase hex.
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 16];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let mut hex = String::with_capacity(64);
    for byte in hasher.finalize() {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

/// Checks a downloaded disk image against the release's manifest.
pub fn verify_archive(path: &Path, manifest: &Manifest) -> Result<(), String> {
    let size = std::fs::metadata(path)
        .map_err(|e| format!("The download is missing: {e}"))?
        .len();
    if size != manifest.archive_size {
        return Err(format!(
            "The download is {size} bytes, but the release says {}. Try again.",
            manifest.archive_size
        ));
    }
    let sha = sha256_file(path).map_err(|e| format!("Bonsai couldn't read the download: {e}"))?;
    if sha != manifest.archive_sha256 {
        return Err(
            "The download doesn't match the release's checksum, so Bonsai didn't install it."
                .to_owned(),
        );
    }
    Ok(())
}

fn run(program: &str, args: &[&std::ffi::OsStr]) -> Result<String, String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{program} could not start: {e}"))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if output.status.success() {
        Ok(text)
    } else {
        Err(text.trim().to_owned())
    }
}

/// The Team ID a bundle is signed by, or `None` when it's unsigned or
/// ad-hoc signed.
#[must_use]
pub fn team_identifier(bundle: &Path) -> Option<String> {
    let out = run(
        "/usr/bin/codesign",
        &["-dv".as_ref(), "--verbose=2".as_ref(), bundle.as_os_str()],
    )
    .ok()?;
    parse_team_identifier(&out)
}

fn parse_team_identifier(codesign: &str) -> Option<String> {
    codesign
        .lines()
        .find_map(|line| line.strip_prefix("TeamIdentifier="))
        .map(str::trim)
        .filter(|team| !team.is_empty() && *team != "not set")
        .map(str::to_owned)
}

fn plist_value(bundle: &Path, key: &str) -> Option<String> {
    run(
        "/usr/libexec/PlistBuddy",
        &[
            "-c".as_ref(),
            format!("Print :{key}").as_ref(),
            bundle.join("Contents/Info.plist").as_os_str(),
        ],
    )
    .ok()
    .map(|v| v.trim().to_owned())
}

/// Copies the app out of a verified disk image into `dest`, and checks its
/// signature, team, bundle identifier and version. Returns the staged app.
pub fn stage(
    dmg: &Path,
    manifest: &Manifest,
    running_team: Option<&str>,
    dest: &Path,
) -> Result<PathBuf, String> {
    let Some(running_team) = running_team else {
        return Err(
            "This copy of Bonsai isn't signed with Developer ID, so it can't check an update's signature."
                .to_owned(),
        );
    };
    if manifest.team_identifier.as_deref() != Some(running_team) {
        return Err(
            "The update is signed by someone else, so Bonsai didn't install it.".to_owned(),
        );
    }
    let mount = dest.join("mount");
    let staged = dest.join("Bonsai.app");
    let _ = std::fs::remove_dir_all(&staged);
    std::fs::create_dir_all(&mount).map_err(|e| e.to_string())?;
    run(
        "/usr/bin/hdiutil",
        &[
            "attach".as_ref(),
            "-nobrowse".as_ref(),
            "-noautoopen".as_ref(),
            "-readonly".as_ref(),
            "-mountpoint".as_ref(),
            mount.as_os_str(),
            dmg.as_os_str(),
        ],
    )
    .map_err(|e| format!("Bonsai couldn't open the disk image: {e}"))?;
    let copied = run(
        "/usr/bin/ditto",
        &[mount.join("Bonsai.app").as_os_str(), staged.as_os_str()],
    );
    let _ = run(
        "/usr/bin/hdiutil",
        &["detach".as_ref(), "-force".as_ref(), mount.as_os_str()],
    );
    copied.map_err(|e| format!("Bonsai couldn't copy the new version: {e}"))?;

    let checks = || -> Result<(), String> {
        run(
            "/usr/bin/codesign",
            &[
                "--verify".as_ref(),
                "--deep".as_ref(),
                "--strict".as_ref(),
                staged.as_os_str(),
            ],
        )
        .map_err(|e| format!("The new version's signature isn't valid: {e}"))?;
        if team_identifier(&staged).as_deref() != Some(running_team) {
            return Err(
                "The new version is signed by someone else, so Bonsai didn't install it."
                    .to_owned(),
            );
        }
        run(
            "/usr/sbin/spctl",
            &[
                "--assess".as_ref(),
                "--type".as_ref(),
                "execute".as_ref(),
                staged.as_os_str(),
            ],
        )
        .map_err(|e| format!("Gatekeeper didn't accept the new version: {e}"))?;
        if plist_value(&staged, "CFBundleIdentifier").as_deref()
            != Some(manifest.bundle_identifier.as_str())
        {
            return Err("The disk image holds a different app.".to_owned());
        }
        if plist_value(&staged, "CFBundleShortVersionString").as_deref()
            != Some(manifest.version.as_str())
        {
            return Err("The disk image holds a different version than the release.".to_owned());
        }
        Ok(())
    };
    if let Err(error) = checks() {
        let _ = std::fs::remove_dir_all(&staged);
        return Err(error);
    }
    Ok(staged)
}

/// The script that swaps the staged app in once Bonsai (`pid`) has quit:
/// the old app moves aside, the new one takes its place, and the old one
/// comes back if the move fails. Paths arrive as arguments, never spliced
/// into the script.
pub const SWAP_SCRIPT: &str = r#"#!/bin/sh
# Bonsai update: $1 pid, $2 installed app, $3 staged app, $4 relaunch (1/0)
pid="$1"; app="$2"; staged="$3"; relaunch="$4"
old="$staged.old"
i=0
while kill -0 "$pid" 2>/dev/null; do
  i=$((i + 1))
  [ "$i" -gt 600 ] && exit 1
  sleep 0.1
done
rm -rf "$old"
if mv "$app" "$old"; then
  if mv "$staged" "$app"; then
    rm -rf "$old"
  else
    mv "$old" "$app"
  fi
fi
if [ "$relaunch" = "1" ]; then
  /usr/bin/open "$app"
fi
"#;

/// Starts the swap in its own process group, so it outlives Bonsai.
pub fn launch_swap(app: &Path, staged: &Path, relaunch: bool) -> Result<(), String> {
    let dir = staged
        .parent()
        .ok_or("The staged update has no folder.")?
        .to_path_buf();
    let script = dir.join("install.sh");
    std::fs::write(&script, SWAP_SCRIPT).map_err(|e| e.to_string())?;
    let mut command = Command::new("/bin/sh");
    command
        .arg(&script)
        .arg(std::process::id().to_string())
        .arg(app)
        .arg(staged)
        .arg(if relaunch { "1" } else { "0" })
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    command
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Bonsai couldn't start the update: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_app_bundle_around_the_executable() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("Bonsai.app");
        std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        std::fs::write(app.join("Contents/Info.plist"), "").unwrap();
        let exe = app.join("Contents/MacOS/bonsai");
        assert_eq!(bundle_of(&exe), Some(app.clone()));
        assert_eq!(bundle_of(&dir.path().join("target/debug/bonsai")), None);
        // A .app folder without a bundle's layout isn't one.
        let fake = dir.path().join("fake.app/bin/bonsai");
        assert_eq!(bundle_of(&fake), None);
    }

    #[test]
    fn checks_the_download_against_the_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Bonsai.dmg");
        std::fs::write(&path, b"abc").unwrap();
        let mut manifest = Manifest {
            version: "0.27.0".into(),
            archive_name: "Bonsai.dmg".into(),
            archive_size: 3,
            archive_sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
                .into(),
            bundle_identifier: "dev.bonsai.Bonsai".into(),
            team_identifier: Some("TEAM".into()),
            notarized: true,
        };
        assert_eq!(verify_archive(&path, &manifest), Ok(()));
        manifest.archive_size = 4;
        assert!(
            verify_archive(&path, &manifest)
                .unwrap_err()
                .contains("bytes")
        );
        manifest.archive_size = 3;
        manifest.archive_sha256 = "0".repeat(64);
        assert!(
            verify_archive(&path, &manifest)
                .unwrap_err()
                .contains("checksum")
        );
    }

    #[test]
    fn staging_refuses_an_unsigned_running_app_or_another_team() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = Manifest {
            version: "0.27.0".into(),
            archive_name: "Bonsai.dmg".into(),
            archive_size: 3,
            archive_sha256: "0".repeat(64),
            bundle_identifier: "dev.bonsai.Bonsai".into(),
            team_identifier: Some("TEAM".into()),
            notarized: true,
        };
        let dmg = dir.path().join("Bonsai.dmg");
        assert!(stage(&dmg, &manifest, None, dir.path()).is_err());
        let error = stage(&dmg, &manifest, Some("OTHER"), dir.path()).unwrap_err();
        assert!(error.contains("someone else"));
    }

    #[test]
    fn reads_the_team_from_codesign() {
        let out = "Executable=/A\nIdentifier=dev.bonsai.Bonsai\nTeamIdentifier=KZX5HZ32P9\n";
        assert_eq!(parse_team_identifier(out).as_deref(), Some("KZX5HZ32P9"));
        assert_eq!(parse_team_identifier("TeamIdentifier=not set\n"), None);
        assert_eq!(parse_team_identifier(""), None);
    }

    #[test]
    fn in_place_install_needs_a_writable_installed_app() {
        if cfg!(target_os = "macos") {
            assert!(in_place_blocker(None).is_some());
            assert!(in_place_blocker(Some(Path::new("/Volumes/Bonsai/Bonsai.app"))).is_some());
            let dir = tempfile::tempdir().unwrap();
            assert!(in_place_blocker(Some(&dir.path().join("Bonsai.app"))).is_none());
        } else {
            assert!(in_place_blocker(None).is_some());
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_swap_script_replaces_the_app_and_keeps_it_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("Applications/Bonsai.app");
        let staged = dir.path().join("Updates/Bonsai.app");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&staged).unwrap();
        std::fs::write(app.join("v"), "old").unwrap();
        std::fs::write(staged.join("v"), "new").unwrap();
        let script = dir.path().join("install.sh");
        std::fs::write(&script, SWAP_SCRIPT).unwrap();
        // A pid that isn't running, so the script doesn't wait.
        let status = Command::new("/bin/sh")
            .arg(&script)
            .args([
                "999999999",
                app.to_str().unwrap(),
                staged.to_str().unwrap(),
                "0",
            ])
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(std::fs::read_to_string(app.join("v")).unwrap(), "new");
        assert!(!staged.exists());
        assert!(!dir.path().join("Updates/Bonsai.app.old").exists());

        // A staged app that vanished leaves the installed one in place.
        let status = Command::new("/bin/sh")
            .arg(&script)
            .args([
                "999999999",
                app.to_str().unwrap(),
                staged.to_str().unwrap(),
                "0",
            ])
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(std::fs::read_to_string(app.join("v")).unwrap(), "new");
    }
}
