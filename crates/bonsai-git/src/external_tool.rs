//! Opening a conflicted or changed file in an external merge or diff tool,
//! through `git mergetool` and `git difftool`.

use std::path::Path;

use crate::{Error, Repository, Result};

/// A merge and diff tool Bonsai offers by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExternalTool {
    /// The name Git knows it by, or Bonsai's own for tools Git doesn't
    /// ship a setup for.
    pub id: &'static str,
    /// The name shown in Settings.
    pub name: &'static str,
    /// The command for a three-way merge, for tools Git doesn't know.
    merge_cmd: Option<&'static str>,
    /// The command for a two-way diff, for tools Git doesn't know.
    diff_cmd: Option<&'static str>,
}

/// The tools in Settings, most common on a Mac first.
pub const EXTERNAL_TOOLS: [ExternalTool; 8] = [
    ExternalTool::git("opendiff", "FileMerge"),
    ExternalTool {
        id: "bonsai-vscode",
        name: "Visual Studio Code",
        merge_cmd: Some(r#"code --wait --merge "$REMOTE" "$LOCAL" "$BASE" "$MERGED""#),
        diff_cmd: Some(r#"code --wait --diff "$LOCAL" "$REMOTE""#),
    },
    ExternalTool {
        id: "bonsai-kaleidoscope",
        name: "Kaleidoscope",
        merge_cmd: Some(
            r#"ksdiff --merge --output "$MERGED" --base "$BASE" -- "$LOCAL" --snapshot "$REMOTE" --snapshot"#,
        ),
        diff_cmd: Some(
            r#"ksdiff --partial-changeset --relative-path "$MERGED" -- "$LOCAL" "$REMOTE""#,
        ),
    },
    ExternalTool::git("bc", "Beyond Compare"),
    ExternalTool::git("smerge", "Sublime Merge"),
    ExternalTool::git("p4merge", "P4Merge"),
    ExternalTool::git("diffmerge", "DiffMerge"),
    ExternalTool::git("meld", "Meld"),
];

impl ExternalTool {
    const fn git(id: &'static str, name: &'static str) -> Self {
        Self {
            id,
            name,
            merge_cmd: None,
            diff_cmd: None,
        }
    }

    /// The tool with this id, if Bonsai offers it.
    #[must_use]
    pub fn find(id: &str) -> Option<Self> {
        EXTERNAL_TOOLS.iter().copied().find(|tool| tool.id == id)
    }
}

/// Which of Git's two commands runs the tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Merge,
    Diff,
}

/// The arguments before `mergetool` or `difftool` and the `--tool` after
/// it: `-c` settings for tools Git doesn't know, and the tool's name.
fn tool_args(tool: &ExternalTool, mode: Mode) -> (Vec<String>, String) {
    let (section, cmd) = match mode {
        Mode::Merge => ("mergetool", tool.merge_cmd),
        Mode::Diff => ("difftool", tool.diff_cmd),
    };
    let mut config = Vec::new();
    if let Some(cmd) = cmd {
        config.push("-c".to_owned());
        config.push(format!("{section}.{}.cmd={cmd}", tool.id));
        if mode == Mode::Merge {
            config.push("-c".to_owned());
            config.push(format!("{section}.{}.trustExitCode=true", tool.id));
        }
    }
    (config, format!("--tool={}", tool.id))
}

impl Repository {
    /// The merge or diff tool Git is set up with, if any.
    fn configured_tool(&self, mode: Mode) -> Option<String> {
        let git = self.git();
        let keys: &[&str] = match mode {
            Mode::Merge => &["merge.tool"],
            Mode::Diff => &["diff.tool", "merge.tool"],
        };
        keys.iter().find_map(|key| {
            git.run_unchecked(&git.command(["config", "--get", key]).cwd(self.root()))
                .ok()
                .filter(|output| output.status.success())
                .map(|output| output.stdout_lossy().trim().to_owned())
                .filter(|value| !value.is_empty())
        })
    }

    fn run_tool(&self, mode: Mode, tool: Option<&str>, rest: &[&str], path: &Path) -> Result<()> {
        let (mut args, tool_flag) = match tool.and_then(ExternalTool::find) {
            Some(tool) => tool_args(&tool, mode),
            None => match self.configured_tool(mode) {
                Some(name) => (Vec::new(), format!("--tool={name}")),
                None => {
                    return Err(Error::Refused(
                        "Choose a merge tool in Settings, or set merge.tool in Git.".into(),
                    ));
                }
            },
        };
        args.push(
            match mode {
                Mode::Merge => "mergetool",
                Mode::Diff => "difftool",
            }
            .to_owned(),
        );
        args.push("--no-prompt".to_owned());
        args.push(tool_flag);
        args.extend(rest.iter().map(|arg| (*arg).to_owned()));
        args.push("--".to_owned());
        args.push(path.to_string_lossy().into_owned());
        let git = self.git();
        git.run(&git.command(args).cwd(self.root()))?;
        Ok(())
    }

    /// Opens a conflicted file in a merge tool and waits for it to close.
    /// When the tool says the merge is done, Git stages the result. `tool`
    /// is an [`ExternalTool`] id; `None` uses Git's `merge.tool`.
    pub fn merge_tool(&self, path: &Path, tool: Option<&str>) -> Result<()> {
        // `git mergetool` reads these as a pattern, whatever it is told, and
        // would open another file and stage it.
        if path.to_string_lossy().contains(['*', '?', '[', '\\']) {
            return Err(Error::Refused(format!(
                "Git can't open {} in a merge tool, because its name has *, ?, [ or \\ in it. Resolve it in Bonsai instead.",
                path.display()
            )));
        }
        self.run_tool(Mode::Merge, tool, &[], path)
    }

    /// Opens a changed file in a diff tool: the work tree against the index,
    /// or with `staged` the index against HEAD. Waits for it to close.
    pub fn diff_tool(&self, path: &Path, staged: bool, tool: Option<&str>) -> Result<()> {
        let rest: &[&str] = if staged { &["--cached"] } else { &[] };
        self.run_tool(Mode::Diff, tool, rest, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_up_tools_git_does_not_know() {
        let code = ExternalTool::find("bonsai-vscode").unwrap();
        let (config, flag) = tool_args(&code, Mode::Merge);
        assert_eq!(flag, "--tool=bonsai-vscode");
        assert_eq!(config[0], "-c");
        assert!(config[1].starts_with("mergetool.bonsai-vscode.cmd=code --wait --merge"));
        assert_eq!(config[3], "mergetool.bonsai-vscode.trustExitCode=true");

        let filemerge = ExternalTool::find("opendiff").unwrap();
        let (config, flag) = tool_args(&filemerge, Mode::Diff);
        assert_eq!(config, Vec::<String>::new());
        assert_eq!(flag, "--tool=opendiff");
        assert_eq!(ExternalTool::find("vimdiff"), None);
    }
}
