//! The single place where git/gh subprocesses are spawned for request-style
//! calls (one-shot runs whose output is captured whole).
//!
//! Every argument is an argv element and no shell is ever involved — this is
//! the injection boundary. Branch names, commit messages and file paths come
//! from the user, so they must never be interpolated into a command line.
//! Commit messages and PR bodies travel over stdin, never argv.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;
use wait_timeout::ChildExt;

#[derive(Debug, Clone, Default)]
pub struct RunResult {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
    pub code: Option<i32>,
}

impl RunResult {
    /// Best user-facing error text.
    pub fn err_text(&self, fallback: &str) -> String {
        let e = self.stderr.trim();
        if !e.is_empty() {
            return e.to_string();
        }
        let o = self.stdout.trim();
        if !o.is_empty() {
            return o.to_string();
        }
        fallback.to_string()
    }
}

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);

pub struct RunOpts<'a> {
    pub timeout: Duration,
    pub input: Option<&'a str>,
}

impl Default for RunOpts<'_> {
    fn default() -> Self {
        Self { timeout: DEFAULT_TIMEOUT, input: None }
    }
}

/// Apply the environment every DevDeck child gets: never let git prompt for
/// credentials (no terminal is attached, so it would hang forever) and keep
/// read-only polling from fighting the user's editor over the index lock.
pub fn base_env(cmd: &mut Command) {
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd.env("FORCE_COLOR", "0");
    cmd.env("PATH", crate::config::login_path());
}

pub fn run(file: &str, args: &[&str], cwd: &Path, opts: RunOpts) -> RunResult {
    let mut cmd = Command::new(file);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(if opts.input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    base_env(&mut cmd);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return RunResult {
                ok: false,
                stdout: String::new(),
                stderr: format!("Failed to run {file}: {e}"),
                code: None,
            }
        }
    };

    if let Some(input) = opts.input {
        if let Some(mut stdin) = child.stdin.take() {
            let data = input.to_string();
            std::thread::spawn(move || {
                let _ = stdin.write_all(data.as_bytes());
            });
        }
    }

    // Drain both pipes on their own threads so a chatty child can never
    // deadlock against a full pipe buffer while we wait on it.
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let t_out = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(o) = out.as_mut() {
            let _ = o.read_to_end(&mut buf);
        }
        buf
    });
    let t_err = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(e) = err.as_mut() {
            let _ = e.read_to_end(&mut buf);
        }
        buf
    });

    let status = match child.wait_timeout(opts.timeout) {
        Ok(Some(s)) => Some(s),
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
            None
        }
        Err(_) => None,
    };

    let stdout = String::from_utf8_lossy(&t_out.join().unwrap_or_default()).to_string();
    let mut stderr = String::from_utf8_lossy(&t_err.join().unwrap_or_default()).to_string();

    match status {
        Some(s) => RunResult { ok: s.success(), stdout, stderr, code: s.code() },
        None => {
            if stderr.is_empty() {
                stderr = format!("{file} timed out after {}s", opts.timeout.as_secs());
            }
            RunResult { ok: false, stdout, stderr, code: None }
        }
    }
}

/// Run and return trimmed stdout, or None when the command failed.
pub fn run_text(file: &str, args: &[&str], cwd: &Path) -> Option<String> {
    let r = run(file, args, cwd, RunOpts::default());
    r.ok.then(|| r.stdout.trim().to_string())
}

/// Fire-and-forget launch of a GUI helper (editor, Finder).
pub fn spawn_detached(file: &str, args: &[&str]) -> std::io::Result<()> {
    let mut cmd = Command::new(file);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    cmd.env("PATH", crate::config::login_path());
    cmd.spawn().map(|_| ())
}

pub fn opener() -> &'static str {
    if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(target_os = "windows") {
        "explorer"
    } else {
        "xdg-open"
    }
}

pub fn open_url(url: &str) {
    let _ = spawn_detached(opener(), &[url]);
}
