//! Runs the system `git` with Bonsai's environment and records each command.

use std::{
    ffi::OsString,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use crate::{Error, GitVersion, Result, redact::redact};

/// How much of stdout a [`CommandRecord`] keeps for the activity log.
const RECORDED_STDOUT_LIMIT: usize = 16 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(5);

/// Set for the askpass program, so Bonsai's binary answers the prompt.
pub const ASKPASS_MODE_ENV: &str = "BONSAI_ASKPASS";

/// Receives a record of every Git command once it finishes.
pub trait CommandLog: Send + Sync {
    fn record(&self, record: &CommandRecord);
}

/// What the activity log shows for one Git command. Credentials in URLs are
/// redacted before the record is built.
#[derive(Clone, Debug)]
pub struct CommandRecord {
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub started_at: SystemTime,
    pub duration: Duration,
    /// `None` when the process was killed by a signal or cancelled.
    pub exit_code: Option<i32>,
    /// The first part of stdout, up to 16 KiB.
    pub stdout: String,
    pub stderr: String,
    pub cancelled: bool,
}

impl CommandRecord {
    /// Exited with status 0.
    #[must_use]
    pub fn succeeded(&self) -> bool {
        self.exit_code == Some(0) && !self.cancelled
    }

    /// The command as a shell line, quoted so it can be pasted into a
    /// terminal in the repository.
    #[must_use]
    pub fn command_line(&self) -> String {
        std::iter::once("git")
            .chain(self.args.iter().map(String::as_str))
            .map(shell_quote)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Only reads the repository (status, log, diff and the like), so the
    /// activity log can hide it by default.
    #[must_use]
    pub fn is_read_only(&self) -> bool {
        let Some(sub) = self.args.first().map(String::as_str) else {
            return true;
        };
        let rest: Vec<&str> = self.args[1..].iter().map(String::as_str).collect();
        match sub {
            "status" | "log" | "diff" | "show" | "rev-parse" | "rev-list" | "for-each-ref"
            | "cat-file" | "ls-tree" | "ls-files" | "merge-base" | "symbolic-ref" | "version"
            | "blame" | "shortlog" | "describe" | "check-ignore" | "check-ref-format" | "var"
            | "show-ref" | "name-rev" | "count-objects" | "diff-tree" | "diff-index"
            | "diff-files" | "fast-export" | "grep" | "merge-tree" | "check-mailmap" => true,
            // Git's own command list, from `--list-cmds=…`.
            sub if sub.starts_with("--list-cmds=") => true,
            "config" => rest
                .iter()
                .any(|a| a.starts_with("--get") || *a == "--list" || *a == "-l"),
            "stash" => matches!(rest.first(), Some(&"list" | &"show")),
            "worktree" => rest.first() == Some(&"list"),
            "reflog" => !matches!(rest.first(), Some(&"expire" | &"delete" | &"drop")),
            "remote" => {
                rest.is_empty() || matches!(rest.first(), Some(&"-v" | &"get-url" | &"show"))
            }
            "branch" | "tag" => {
                rest.is_empty()
                    || rest.iter().any(|a| {
                        matches!(
                            *a,
                            "--list"
                                | "-l"
                                | "--contains"
                                | "--merged"
                                | "--no-merged"
                                | "--format"
                        ) || a.starts_with("--format=")
                    })
            }
            _ => false,
        }
    }
}

/// Quotes one word for a POSIX shell, leaving plain words alone.
fn shell_quote(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./=:@,+%^".contains(&b));
    if plain {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// Set from any thread to stop a running command; the process is killed.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// Whether `other` is this token or a clone of it.
    #[must_use]
    pub fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// The located `git` binary and how Bonsai runs it.
#[derive(Clone)]
pub struct Git {
    program: PathBuf,
    version: GitVersion,
    askpass: Option<PathBuf>,
    /// Extra environment for every command.
    env: Vec<(OsString, OsString)>,
    log: Option<Arc<dyn CommandLog>>,
    /// Whether `git grep --perl-regexp` works, once asked.
    perl_regex: Arc<std::sync::OnceLock<bool>>,
    /// A `PATH` for Git and what it runs (hooks), shared by every copy of
    /// this Git, so it can be set after repositories have opened.
    path: Arc<std::sync::RwLock<Option<OsString>>>,
}

impl std::fmt::Debug for Git {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Git")
            .field("program", &self.program)
            .field("version", &self.version)
            .field("askpass", &self.askpass)
            .finish_non_exhaustive()
    }
}

impl Git {
    /// Finds `git`: the configured path if given, otherwise `git` on `PATH`,
    /// and checks that it is at least [`GitVersion::MINIMUM`].
    pub fn locate(configured: Option<&Path>) -> Result<Self> {
        let program = configured.map_or_else(|| PathBuf::from("git"), Path::to_path_buf);
        let output = Command::new(&program)
            .arg("version")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .output()
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    Error::GitNotFound
                } else {
                    Error::Spawn(error)
                }
            })?;
        if !output.status.success() {
            return Err(Error::GitNotFound);
        }
        let version = GitVersion::parse(&String::from_utf8_lossy(&output.stdout))?;
        if version < GitVersion::MINIMUM {
            return Err(Error::GitTooOld {
                found: version,
                required: GitVersion::MINIMUM,
            });
        }
        Ok(Self {
            program,
            version,
            askpass: None,
            env: Vec::new(),
            log: None,
            perl_regex: Arc::default(),
            path: Arc::default(),
        })
    }

    /// Whether this Git was built with PCRE, so `git grep --perl-regexp`
    /// works; asked once, in `cwd`, which must be in a repository.
    pub(crate) fn supports_perl_regex(&self, cwd: &Path) -> bool {
        *self.perl_regex.get_or_init(|| {
            let probe = self.command([
                "grep",
                "--cached",
                "--perl-regexp",
                "--quiet",
                "-e",
                "x",
                "--",
                "bonsai-probe-matches-no-file",
            ]);
            self.run_unchecked(&probe.cwd(cwd)).is_ok_and(|output| {
                // 1: nothing matched, so the pattern was read.
                output.status.code() == Some(1)
            })
        })
    }

    #[must_use]
    pub fn version(&self) -> GitVersion {
        self.version
    }

    #[must_use]
    pub fn program(&self) -> &Path {
        &self.program
    }

    /// Answers HTTPS credential prompts with this program (Bonsai's askpass
    /// mode, ADR 3). Git runs it with the prompt as its only argument and
    /// [`ASKPASS_MODE_ENV`] set, so Bonsai's binary knows to answer instead
    /// of opening a window.
    #[must_use]
    pub fn with_askpass(mut self, program: impl Into<PathBuf>) -> Self {
        self.askpass = Some(program.into());
        self
    }

    /// Runs Git, and the hooks and helpers it starts, with `path` as
    /// `PATH` (such as the person's shell's), or Bonsai's own with `None`.
    /// Every copy of this Git sees the change.
    pub fn use_path(&self, path: Option<OsString>) {
        if let Ok(mut shared) = self.path.write() {
            *shared = path;
        }
    }

    /// The `PATH` set with [`Self::use_path`], if any.
    #[must_use]
    pub fn path(&self) -> Option<OsString> {
        self.path.read().ok().and_then(|path| path.clone())
    }

    /// An environment variable as Git will see it: one set with
    /// [`Self::with_env`], else Bonsai's own.
    #[must_use]
    pub fn env_var(&self, key: &str) -> Option<String> {
        self.env
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.to_string_lossy().into_owned())
            .or_else(|| std::env::var(key).ok())
            .filter(|value| !value.is_empty())
    }

    /// Sets an environment variable for every command, such as the accounts
    /// askpass may answer for. Values are not recorded in the activity log.
    #[must_use]
    pub fn with_env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Sends a [`CommandRecord`] for every command to `log`.
    #[must_use]
    pub fn with_log(mut self, log: Arc<dyn CommandLog>) -> Self {
        self.log = Some(log);
        self
    }

    /// This Git without its log, for background checks that run many
    /// commands no one needs to read.
    #[must_use]
    pub fn without_log(&self) -> Self {
        Self {
            log: None,
            ..self.clone()
        }
    }

    /// Starts building a command.
    pub fn command<I, S>(&self, args: I) -> GitCommand
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        GitCommand {
            args: args.into_iter().map(Into::into).collect(),
            cwd: None,
            stdin: None,
            env: Vec::new(),
            cancel: None,
            timeout: None,
            stdout_limit: None,
            on_stderr: None,
            private: false,
            grace: None,
        }
    }

    /// Runs `command` and fails with [`Error::Failed`] on a non-zero exit.
    pub fn run(&self, command: &GitCommand) -> Result<Output> {
        let output = self.run_unchecked(command)?;
        if output.status.success() {
            Ok(output)
        } else {
            Err(Error::Failed {
                record: Box::new(output.record),
            })
        }
    }

    /// Runs `command` and returns its output whatever the exit code. Only a
    /// failure to start or a cancellation is an error.
    pub fn run_unchecked(&self, command: &GitCommand) -> Result<Output> {
        let started_at = SystemTime::now();
        let started = Instant::now();
        let mut child = self.spawn(command)?;

        let stdin_writer = command.stdin.clone().and_then(|bytes| {
            let mut stdin = child.stdin.take()?;
            Some(thread::spawn(move || {
                // A command that exits early closes the pipe; that is not an error here.
                let _ = stdin.write_all(&bytes);
            }))
        });
        // Set by the reader once the output passes its limit.
        let overflowed = Arc::new(AtomicBool::new(false));
        let shared = command.grace.is_some();
        let stdout_reader = match command.stdout_limit {
            Some(limit) => PipeReader {
                handle: read_at_most(child.stdout.take(), limit, overflowed.clone()),
                shared: None,
            },
            None => PipeReader::start(child.stdout.take(), None, shared),
        };
        let stderr_reader =
            PipeReader::start(child.stderr.take(), command.on_stderr.clone(), shared);

        let mut cancelled = false;
        let mut timed_out = false;
        let status = loop {
            if let Some(status) = child.try_wait().map_err(Error::Spawn)? {
                break status;
            }
            timed_out = command
                .timeout
                .is_some_and(|limit| started.elapsed() >= limit);
            if timed_out
                || overflowed.load(Ordering::Relaxed)
                || command
                    .cancel
                    .as_ref()
                    .is_some_and(CancelToken::is_cancelled)
            {
                cancelled = true;
                if let Some(grace) = command.grace {
                    signal_group(child.id(), Signal::Term);
                    // Git passes the signal on and dies at once; what it
                    // ran is still cleaning up, so wait for the whole group.
                    let asked = Instant::now();
                    while asked.elapsed() < grace && group_alive(child.id()) {
                        let _ = child.try_wait();
                        thread::sleep(POLL_INTERVAL);
                    }
                }
                kill_tree(&mut child);
                let status = child.wait().map_err(Error::Spawn)?;
                // A child Git was forking as the group was killed can miss
                // the signal and hold the output pipes open; the group
                // outlives its leader, so kill it again.
                kill_group(child.id());
                break status;
            }
            thread::sleep(POLL_INTERVAL);
        };

        // Something a gently stopped command left running can hold stdin
        // open without reading it; don't wait on the writer then.
        if let Some(writer) = stdin_writer
            && command.grace.is_none()
        {
            let _ = writer.join();
        }
        let (stdout, stderr) = if command.grace.is_some() {
            // Something the command left in the background can hold the
            // pipes open long after it's done, as a terminal would never
            // notice; give it a moment, then take what came.
            let exited = Instant::now();
            let grace = command.grace.unwrap_or_default();
            while !(stdout_reader.handle.is_finished() && stderr_reader.handle.is_finished())
                && exited.elapsed() < grace
            {
                thread::sleep(POLL_INTERVAL);
            }
            (stdout_reader.so_far(), stderr_reader.so_far())
        } else {
            (stdout_reader.finish(), stderr_reader.finish())
        };

        let record = CommandRecord {
            args: if command.private {
                let mut subcommand = false;
                // After `--`, everything is a value.
                let mut values = false;
                command
                    .args
                    .iter()
                    .map(|arg| {
                        let arg = arg.to_string_lossy();
                        // Only plain flags show: a value can start with a dash.
                        let flag = arg.starts_with('-')
                            && arg
                                .trim_start_matches('-')
                                .starts_with(|c: char| c.is_ascii_alphabetic())
                            && arg.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
                        if arg == "--" && subcommand && !values {
                            values = true;
                            return arg.into_owned();
                        }
                        if !values && (flag || !subcommand) {
                            subcommand |= !arg.starts_with('-');
                            redact(&arg)
                        } else {
                            "***".to_owned()
                        }
                    })
                    .collect()
            } else {
                command
                    .args
                    .iter()
                    .map(|arg| redact(&arg.to_string_lossy()))
                    .collect()
            },
            cwd: command.cwd.clone(),
            started_at,
            duration: started.elapsed(),
            exit_code: if cancelled { None } else { status.code() },
            stdout: if command.private {
                String::new()
            } else {
                redact(&String::from_utf8_lossy(
                    &stdout[..stdout.len().min(RECORDED_STDOUT_LIMIT)],
                ))
            },
            stderr: if command.private {
                crate::redact::redact_trace(&String::from_utf8_lossy(&stderr))
            } else {
                redact(&String::from_utf8_lossy(&stderr))
            },
            cancelled,
        };
        if let Some(log) = &self.log {
            log.record(&record);
        }
        if timed_out {
            return Err(Error::TimedOut(started.elapsed()));
        }
        // Also when the command ended by itself just after: what was
        // read isn't all of it.
        if let Some(limit) = command
            .stdout_limit
            .filter(|_| overflowed.load(Ordering::Relaxed))
        {
            return Err(Error::TooMuchOutput(limit));
        }
        if cancelled {
            return Err(Error::Cancelled);
        }
        Ok(Output {
            status,
            stdout,
            stderr,
            record,
        })
    }

    /// Starts `command` and hands back its output as it arrives, for output
    /// too long to wait for, such as a whole history. Stdin and cancellation
    /// are not used: drop the stream to stop the command.
    pub fn stream(&self, command: &GitCommand) -> Result<OutputStream> {
        let started_at = SystemTime::now();
        let started = Instant::now();
        let mut child = self.spawn(command)?;
        let stdout = child.stdout.take().map(std::io::BufReader::new);
        let stderr = read_to_end(child.stderr.take(), command.on_stderr.clone());
        Ok(OutputStream {
            child,
            stdout,
            stderr: Some(stderr),
            log: self.log.clone(),
            args: command.args.clone(),
            cwd: command.cwd.clone(),
            started_at,
            started,
            head: Vec::new(),
        })
    }

    fn spawn(&self, command: &GitCommand) -> Result<std::process::Child> {
        let mut process = Command::new(&self.program);
        process
            .args(["-c", "color.ui=never", "-c", "core.quotepath=false"])
            .args(&command.args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(if command.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Its own process group, so cancelling also stops hooks, credential
        // helpers and ssh that Git started (they hold the output pipes open).
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut process, 0);
        if let Some(askpass) = &self.askpass {
            process
                .env("GIT_ASKPASS", askpass)
                .env(ASKPASS_MODE_ENV, "1");
        }
        if let Some(path) = self.path() {
            process.env("PATH", path);
        }
        for (key, value) in &self.env {
            process.env(key, value);
        }
        if let Some(cwd) = &command.cwd {
            process.current_dir(cwd);
        }
        for (key, value) in &command.env {
            process.env(key, value);
        }

        process.spawn().map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                Error::GitNotFound
            } else {
                Error::Spawn(error)
            }
        })
    }
}

/// A running command's output, read a record at a time. Dropping it stops
/// the command if it is still running, and logs it.
pub struct OutputStream {
    child: std::process::Child,
    stdout: Option<std::io::BufReader<std::process::ChildStdout>>,
    stderr: Option<thread::JoinHandle<Vec<u8>>>,
    log: Option<Arc<dyn CommandLog>>,
    args: Vec<OsString>,
    cwd: Option<PathBuf>,
    started_at: SystemTime,
    started: Instant,
    /// The first part of stdout, for the log.
    head: Vec<u8>,
}

impl std::fmt::Debug for OutputStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutputStream")
            .field("args", &self.args)
            .finish_non_exhaustive()
    }
}

impl OutputStream {
    /// The next record ending in `delimiter`, without it, or `None` at the
    /// end. A command that ended in failure is an error once its output is
    /// read.
    pub fn next_record(&mut self, delimiter: u8) -> Result<Option<Vec<u8>>> {
        let Some(stdout) = self.stdout.as_mut() else {
            return Ok(None);
        };
        let mut record = Vec::new();
        std::io::BufRead::read_until(stdout, delimiter, &mut record).map_err(Error::Spawn)?;
        if self.head.len() < RECORDED_STDOUT_LIMIT {
            let room = RECORDED_STDOUT_LIMIT - self.head.len();
            self.head
                .extend_from_slice(&record[..record.len().min(room)]);
        }
        if record.is_empty() {
            self.stdout = None;
            let record = self.finish(false)?;
            return if record.succeeded() {
                Ok(None)
            } else {
                Err(Error::Failed {
                    record: Box::new(record),
                })
            };
        }
        if record.last() == Some(&delimiter) {
            record.pop();
        }
        Ok(Some(record))
    }

    /// Waits for (or with `kill`, stops) the command and logs it once.
    fn finish(&mut self, kill: bool) -> Result<CommandRecord> {
        if kill {
            kill_tree(&mut self.child);
        }
        let status = self.child.wait().map_err(Error::Spawn)?;
        if kill {
            kill_group(self.child.id());
        }
        let stderr = self
            .stderr
            .take()
            .and_then(|reader| reader.join().ok())
            .unwrap_or_default();
        let record = CommandRecord {
            args: self
                .args
                .iter()
                .map(|arg| redact(&arg.to_string_lossy()))
                .collect(),
            cwd: self.cwd.clone(),
            started_at: self.started_at,
            duration: self.started.elapsed(),
            exit_code: if kill { None } else { status.code() },
            stdout: redact(&String::from_utf8_lossy(&self.head)),
            stderr: redact(&String::from_utf8_lossy(&stderr)),
            cancelled: kill,
        };
        if let Some(log) = self.log.take() {
            log.record(&record);
        }
        Ok(record)
    }
}

impl Drop for OutputStream {
    fn drop(&mut self) {
        if self.stderr.is_some() {
            self.stdout = None;
            let _ = self.finish(true);
        }
    }
}

fn kill_tree(child: &mut std::process::Child) {
    kill_group(child.id());
    let _ = child.kill();
}

/// Puts an interactive shell (`-i`) in its own process group, so cancelling
/// stops what it started too, unless Bonsai has a terminal: a shell in a
/// background group of a terminal stops itself as soon as it starts.
pub fn shell_process_group(process: &mut std::process::Command) {
    static HAS_TERMINAL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let has_terminal = *HAS_TERMINAL.get_or_init(|| std::fs::File::open("/dev/tty").is_ok());
    #[cfg(unix)]
    if !has_terminal {
        std::os::unix::process::CommandExt::process_group(process, 0);
    }
    #[cfg(not(unix))]
    let _ = (process, has_terminal);
}

/// Kills the process group `id` leads, when there is one.
pub fn kill_group(id: u32) {
    signal_group(id, Signal::Kill);
}

#[derive(Clone, Copy)]
enum Signal {
    Term,
    Kill,
}

/// Whether any process in the group led by `id` is still running.
fn group_alive(id: u32) -> bool {
    #[cfg(unix)]
    {
        i32::try_from(id)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
            .is_some_and(|group| rustix::process::test_kill_process_group(group).is_ok())
    }
    #[cfg(not(unix))]
    {
        let _ = id;
        false
    }
}

fn signal_group(id: u32, signal: Signal) {
    #[cfg(unix)]
    if let Some(group) = i32::try_from(id)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let signal = match signal {
            Signal::Term => rustix::process::Signal::TERM,
            Signal::Kill => rustix::process::Signal::KILL,
        };
        let _ = rustix::process::kill_process_group(group, signal);
    }
    #[cfg(not(unix))]
    let _ = (id, signal);
}

/// A pipe read on its own thread.
struct PipeReader {
    handle: thread::JoinHandle<Vec<u8>>,
    /// What's been read so far, when it can be taken before the end.
    shared: Option<std::sync::Arc<std::sync::Mutex<Option<Vec<u8>>>>>,
}

impl PipeReader {
    /// Starts reading; `shared` keeps what's read where [`Self::so_far`]
    /// can take it before the pipe closes.
    fn start<R: Read + Send + 'static>(
        pipe: Option<R>,
        sink: Option<LineSink>,
        shared: bool,
    ) -> Self {
        if !shared {
            return Self {
                handle: read_to_end(pipe, sink),
                shared: None,
            };
        }
        let buffer = std::sync::Arc::new(std::sync::Mutex::new(Some(Vec::new())));
        let filled = buffer.clone();
        let handle = thread::spawn(move || {
            let Some(mut pipe) = pipe else {
                return Vec::new();
            };
            let mut chunk = [0_u8; 4096];
            let mut line = Vec::new();
            loop {
                let read = match pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => read,
                };
                if let Some(sink) = &sink {
                    for byte in &chunk[..read] {
                        if matches!(byte, b'\r' | b'\n') {
                            if !line.is_empty() {
                                (sink.0)(&String::from_utf8_lossy(&line));
                                line.clear();
                            }
                        } else {
                            line.push(*byte);
                        }
                    }
                }
                // Once taken, keep draining the pipe, so whatever holds it
                // isn't cut off, but keep none of it.
                if let Some(bytes) = filled
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_mut()
                {
                    bytes.extend_from_slice(&chunk[..read]);
                }
            }
            if let Some(sink) = &sink
                && !line.is_empty()
            {
                (sink.0)(&String::from_utf8_lossy(&line));
            }
            Vec::new()
        });
        Self {
            handle,
            shared: Some(buffer),
        }
    }

    /// Waits for the pipe to close and returns all it carried.
    fn finish(self) -> Vec<u8> {
        let bytes = self.handle.join().unwrap_or_default();
        match self.shared {
            Some(buffer) => take(&buffer),
            None => bytes,
        }
    }

    /// What's been read so far, leaving the thread to whatever still holds
    /// the pipe open.
    fn so_far(self) -> Vec<u8> {
        match self.shared {
            Some(buffer) => take(&buffer),
            None if self.handle.is_finished() => self.handle.join().unwrap_or_default(),
            None => Vec::new(),
        }
    }
}

/// Takes what a shared reader has kept, and has it keep no more.
fn take(buffer: &std::sync::Mutex<Option<Vec<u8>>>) -> Vec<u8> {
    buffer
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
        .unwrap_or_default()
}

/// Reads a pipe to its end. With a sink, each line is also passed on as it
/// arrives; Git ends progress updates with `\r`, so both `\r` and `\n` end a
/// line.
fn read_to_end<R: Read + Send + 'static>(
    pipe: Option<R>,
    sink: Option<LineSink>,
) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let Some(mut pipe) = pipe else {
            return bytes;
        };
        let Some(sink) = sink else {
            let _ = pipe.read_to_end(&mut bytes);
            return bytes;
        };
        let mut chunk = [0_u8; 4096];
        let mut line_start = 0;
        loop {
            let read = match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            bytes.extend_from_slice(&chunk[..read]);
            while let Some(end) = bytes[line_start..]
                .iter()
                .position(|b| *b == b'\r' || *b == b'\n')
            {
                let line = &bytes[line_start..line_start + end];
                if !line.is_empty() {
                    (sink.0)(&String::from_utf8_lossy(line));
                }
                line_start += end + 1;
            }
        }
        if line_start < bytes.len() {
            (sink.0)(&String::from_utf8_lossy(&bytes[line_start..]));
        }
        bytes
    })
}

/// Reads a pipe to its end or until it has given more than `limit`
/// bytes, whichever comes first: then `overflowed` is set, the pipe is
/// let go, and what was read up to the limit is returned.
fn read_at_most<R: Read + Send + 'static>(
    pipe: Option<R>,
    limit: usize,
    overflowed: Arc<AtomicBool>,
) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let Some(mut pipe) = pipe else {
            return bytes;
        };
        let mut chunk = [0_u8; 16 * 1024];
        loop {
            let read = match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            if bytes.len() + read > limit {
                bytes.extend_from_slice(&chunk[..limit - bytes.len()]);
                overflowed.store(true, Ordering::Relaxed);
                break;
            }
            bytes.extend_from_slice(&chunk[..read]);
        }
        bytes
    })
}

/// Receives stderr line by line while a command runs.
#[derive(Clone)]
pub struct LineSink(Arc<dyn Fn(&str) + Send + Sync>);

impl std::fmt::Debug for LineSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LineSink")
    }
}

/// One Git invocation, built with [`Git::command`].
#[derive(Clone, Debug)]
pub struct GitCommand {
    args: Vec<OsString>,
    cwd: Option<PathBuf>,
    stdin: Option<Vec<u8>>,
    env: Vec<(OsString, OsString)>,
    cancel: Option<CancelToken>,
    timeout: Option<Duration>,
    /// The most standard output that is kept: see [`Self::stdout_limit`].
    stdout_limit: Option<usize>,
    on_stderr: Option<LineSink>,
    /// Keeps values and output out of the activity log.
    private: bool,
    /// How long a stopped command gets to clean up after `SIGTERM`
    /// before it's killed; `None` kills it at once.
    grace: Option<Duration>,
}

impl GitCommand {
    #[must_use]
    pub fn cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    #[must_use]
    pub fn stdin(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(bytes.into());
        self
    }

    #[must_use]
    pub fn env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    #[must_use]
    pub fn cancel(mut self, token: CancelToken) -> Self {
        self.cancel = Some(token);
        self
    }

    /// Stops the command, like a cancellation, once it has run this long;
    /// it then fails with [`Error::TimedOut`].
    #[must_use]
    pub fn timeout(mut self, limit: Duration) -> Self {
        self.timeout = Some(limit);
        self
    }

    /// Stops the command once it has written more than `bytes` to its
    /// standard output; it then fails with [`Error::TooMuchOutput`].
    /// Nothing past the limit is read into memory: for output whose
    /// size somebody else decides, such as the diff of a file of any
    /// size.
    #[must_use]
    pub fn stdout_limit(mut self, bytes: usize) -> Self {
        self.stdout_limit = Some(bytes);
        self
    }

    /// Stops the command with `SIGTERM` first when it's cancelled or times
    /// out, and kills it only if it's still running `grace` later, so
    /// something like a hook that set changes aside can put them back.
    /// Once it exits, waits at most `grace` for output that something it
    /// left in the background holds open.
    #[must_use]
    pub fn stop_gently(mut self, grace: Duration) -> Self {
        self.grace = Some(grace);
        self
    }

    /// Calls `sink` with each stderr line as it arrives, such as `--progress`
    /// updates. Stderr is still returned in full.
    #[must_use]
    pub fn on_stderr(mut self, sink: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.on_stderr = Some(LineSink(Arc::new(sink)));
        self
    }

    /// Records only the command's options and subcommand in the activity
    /// log: its other arguments and its output may hold secrets, such as
    /// settings read or written by `git config`. Put values after `--`: a
    /// value can look like an option. Streamed commands ignore this.
    #[must_use]
    pub fn private(mut self) -> Self {
        self.private = true;
        self
    }
}

/// A finished command's raw output.
#[derive(Debug)]
pub struct Output {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub record: CommandRecord,
}

impl Output {
    /// Stdout as UTF-8, replacing invalid sequences.
    #[must_use]
    pub fn stdout_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}
