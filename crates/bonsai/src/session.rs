//! What Bonsai restores on launch: open tabs and pane sizes.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const DEFAULT_SIDEBAR_WIDTH: f32 = 240.;
pub const DEFAULT_DETAIL_WIDTH: f32 = 520.;
/// How many recently opened repositories are remembered.
pub const MAX_RECENTS: usize = 20;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    /// Work tree (or bare git dir) paths of the open tabs, in order.
    pub tabs: Vec<PathBuf>,
    pub active_tab: usize,
    pub sidebar_open: bool,
    pub sidebar_width: f32,
    /// Width of the center list pane; the detail pane takes the rest.
    pub list_width: f32,
    /// Recently opened repositories, most recent first.
    pub recents: Vec<PathBuf>,
    /// Repositories pinned to the top of the Welcome screen, in the order
    /// they were pinned. Clearing Recent keeps them.
    pub pinned: Vec<PathBuf>,
    /// The folder the last clone went into.
    pub clone_parent: Option<PathBuf>,
    /// Where the window was, restored on the next launch.
    pub window: Option<WindowState>,
    /// The Bonsai version that last ran, so an update can say what's new.
    pub last_version: Option<String>,
}

/// The window's frame and state, in screen points.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowState {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub maximized: bool,
    #[serde(default)]
    pub fullscreen: bool,
}

impl WindowState {
    /// Whether enough of the window would show on a display with
    /// `display` bounds (`x`, `y`, `width`, `height`) to grab it: at least
    /// 120 by 40 points, so a window left on a disconnected display isn't
    /// restored off screen.
    #[must_use]
    pub fn visible_on(&self, display: (f32, f32, f32, f32)) -> bool {
        let (dx, dy, dw, dh) = display;
        let overlap_w = (self.x + self.width).min(dx + dw) - self.x.max(dx);
        let overlap_h = (self.y + self.height).min(dy + dh) - self.y.max(dy);
        self.width >= 100. && self.height >= 100. && overlap_w >= 120. && overlap_h >= 40.
    }
}

impl Default for Session {
    fn default() -> Self {
        Self {
            tabs: Vec::new(),
            active_tab: 0,
            sidebar_open: true,
            sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            list_width: DEFAULT_DETAIL_WIDTH,
            recents: Vec::new(),
            pinned: Vec::new(),
            clone_parent: None,
            window: None,
            last_version: None,
        }
    }
}

impl Session {
    /// Moves `path` to the front of the recents.
    pub fn remember(&mut self, path: &Path) {
        self.recents.retain(|recent| recent != path);
        self.recents.insert(0, path.to_path_buf());
        self.recents.truncate(MAX_RECENTS);
    }

    /// Removes `path` from the recents, and unpins it.
    pub fn forget(&mut self, path: &Path) {
        self.recents.retain(|recent| recent != path);
        self.pinned.retain(|pinned| pinned != path);
    }

    /// Pins `path` to the top of the Welcome screen, or unpins it.
    /// Returns whether it is pinned now.
    pub fn toggle_pin(&mut self, path: &Path) -> bool {
        if self.pinned.iter().any(|pinned| pinned == path) {
            self.pinned.retain(|pinned| pinned != path);
            false
        } else {
            self.pinned.push(path.to_path_buf());
            true
        }
    }

    /// The recents that aren't pinned, most recent first.
    pub fn unpinned_recents(&self) -> impl Iterator<Item = &PathBuf> {
        self.recents
            .iter()
            .filter(|recent| !self.pinned.contains(recent))
    }

    /// Reads the session, falling back to the default when the file is
    /// missing or unreadable.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Writes atomically: a crash never leaves a half-written file.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temp = path.with_extension("json.tmp");
        std::fs::write(&temp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(temp, path)
    }
}

/// Bonsai's folder for things it can make again, like the worktree it
/// tests commits in: `~/Library/Caches/Bonsai` on macOS, the XDG cache
/// folder elsewhere, or `cache` in `BONSAI_DATA_DIR` when that is set.
#[must_use]
pub fn cache_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("BONSAI_DATA_DIR") {
        return PathBuf::from(dir).join("cache");
    }
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("."), PathBuf::from);
    if cfg!(target_os = "macos") {
        home.join("Library/Caches/Bonsai")
    } else {
        std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".cache"))
            .join("bonsai")
    }
}

/// Bonsai's folder for settings, recents and the session:
/// `~/Library/Application Support/Bonsai` on macOS, the XDG data folder
/// elsewhere. `BONSAI_DATA_DIR` overrides it (tests, development).
#[must_use]
pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("BONSAI_DATA_DIR") {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("."), PathBuf::from);
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Bonsai")
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".local/share"))
            .join("bonsai")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_restores_only_onto_a_display_it_fits() {
        let window = WindowState {
            x: 100.,
            y: 80.,
            width: 1280.,
            height: 820.,
            maximized: false,
            fullscreen: false,
        };
        let laptop = (0., 0., 1512., 982.);
        assert!(window.visible_on(laptop));
        // Left on an external display to the right that's gone now.
        let gone = WindowState { x: 1800., ..window };
        assert!(!gone.visible_on(laptop));
        assert!(gone.visible_on((1512., 0., 2560., 1440.)));
        // Just a sliver showing isn't enough.
        let sliver = WindowState { x: 1450., ..window };
        assert!(!sliver.visible_on(laptop));
    }

    #[test]
    fn pinned_repositories_stay_apart_from_recents() {
        let mut session = Session::default();
        for name in ["/a", "/b", "/c"] {
            session.remember(Path::new(name));
        }
        assert!(session.toggle_pin(Path::new("/a")));
        assert!(session.toggle_pin(Path::new("/z")));
        let unpinned: Vec<_> = session.unpinned_recents().cloned().collect();
        assert_eq!(unpinned, [PathBuf::from("/c"), PathBuf::from("/b")]);
        // Pins outlast a full recents list and an old file without them.
        for i in 0..25 {
            session.remember(Path::new(&format!("/r{i}")));
        }
        assert_eq!(session.pinned, [PathBuf::from("/a"), PathBuf::from("/z")]);
        assert!(!session.toggle_pin(Path::new("/z")));
        session.forget(Path::new("/a"));
        assert_eq!(session.pinned, Vec::<PathBuf>::new());
        let old: Session = serde_json::from_str(r#"{"recents":["/a"]}"#).unwrap();
        assert_eq!(old.pinned, Vec::<PathBuf>::new());
    }

    #[test]
    fn recents_are_most_recent_first_unique_and_capped() {
        let mut session = Session::default();
        for i in 0..25 {
            session.remember(Path::new(&format!("/r{i}")));
        }
        assert_eq!(session.recents.len(), MAX_RECENTS);
        assert_eq!(session.recents[0], PathBuf::from("/r24"));
        session.remember(Path::new("/r10"));
        assert_eq!(session.recents[0], PathBuf::from("/r10"));
        assert_eq!(
            session
                .recents
                .iter()
                .filter(|p| p.as_path() == Path::new("/r10"))
                .count(),
            1
        );
        session.forget(Path::new("/r10"));
        assert!(!session.recents.contains(&PathBuf::from("/r10")));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        session.save(&path).unwrap();
        assert_eq!(Session::load(&path).recents, session.recents);
    }

    #[test]
    fn round_trips_and_tolerates_missing_or_partial_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/session.json");
        assert_eq!(Session::load(&path), Session::default());

        let session = Session {
            tabs: vec!["/a".into(), "/b".into()],
            active_tab: 1,
            sidebar_open: false,
            sidebar_width: 300.,
            list_width: 400.,
            recents: vec!["/b".into()],
            pinned: vec!["/c".into()],
            clone_parent: Some("/src".into()),
            window: Some(WindowState {
                x: 10.,
                y: 20.,
                width: 1200.,
                height: 800.,
                maximized: true,
                fullscreen: false,
            }),
            last_version: Some("0.26.0".into()),
        };
        session.save(&path).unwrap();
        assert_eq!(Session::load(&path), session);

        std::fs::write(&path, r#"{"tabs":["/x"]}"#).unwrap();
        let partial = Session::load(&path);
        assert_eq!(partial.tabs, [PathBuf::from("/x")]);
        assert!(partial.sidebar_open);

        std::fs::write(&path, "not json").unwrap();
        assert_eq!(Session::load(&path), Session::default());
    }
}
