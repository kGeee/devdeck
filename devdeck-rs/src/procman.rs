//! Process manager: dev servers and one-shot tasks (npm scripts, git sync,
//! project actions), with bounded log buffers and live status.
//!
//! Every child runs in its own process group so stopping it kills the whole
//! tree — dev servers fork watchers and compilers that would otherwise be
//! orphaned and keep the port bound.

use regex::Regex;
use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::bg;
use crate::util::now_ms;

const MAX_LOG_LINES: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcStatus {
    Stopped,
    Starting,
    Running,
    Crashed,
}

impl ProcStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stopped => "Stopped",
            Self::Starting => "Starting",
            Self::Running => "Running",
            Self::Crashed => "Crashed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskKind {
    Server,
    Script,
    Git,
    Action,
}

/// Deliberately separate from ProcStatus: a one-shot run exiting 0 is
/// "succeeded", which is not a meaningful state for a dev server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Running,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogStream {
    Stdout,
    Stderr,
    System,
}

#[derive(Debug, Clone)]
pub struct LogLine {
    pub id: u64,
    pub time: i64,
    pub stream: LogStream,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct ProcessState {
    pub status: ProcStatus,
    pub pid: Option<u32>,
    pub started_at: Option<i64>,
    pub detected_port: Option<u16>,
    pub exit_code: Option<i32>,
    pub log_count: usize,
}

#[derive(Debug, Clone)]
pub struct TaskView {
    pub key: String,
    pub project: String,
    pub label: String,
    pub kind: TaskKind,
    pub status: TaskStatus,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    pub exit_code: Option<i32>,
}

struct Managed {
    project: String,
    label: String,
    kind: TaskKind,
    pid: Option<u32>,
    status: ProcStatus,
    started_at: Option<i64>,
    ended_at: Option<i64>,
    detected_port: Option<u16>,
    exit_code: Option<i32>,
    logs: VecDeque<LogLine>,
    /// Monotonic across restarts so line ids stay unique.
    log_seq: u64,
    stopping: bool,
    /// Bumped per launch; threads from an earlier run check it before writing.
    generation: u64,
}

impl Managed {
    fn new(key: &str) -> Self {
        Self {
            project: key.to_string(),
            label: "dev".into(),
            kind: TaskKind::Server,
            pid: None,
            status: ProcStatus::Stopped,
            started_at: None,
            ended_at: None,
            detected_port: None,
            exit_code: None,
            logs: VecDeque::new(),
            log_seq: 0,
            stopping: false,
            generation: 0,
        }
    }

    fn state(&self) -> ProcessState {
        ProcessState {
            status: self.status,
            pid: self.pid,
            started_at: self.started_at,
            detected_port: self.detected_port,
            exit_code: self.exit_code,
            log_count: self.logs.len(),
        }
    }

    fn task_view(&self, key: &str) -> TaskView {
        TaskView {
            key: key.to_string(),
            project: self.project.clone(),
            label: self.label.clone(),
            kind: self.kind,
            status: if self.pid.is_some() {
                TaskStatus::Running
            } else if self.exit_code == Some(0) {
                TaskStatus::Succeeded
            } else {
                TaskStatus::Failed
            },
            started_at: self.started_at,
            ended_at: self.ended_at,
            exit_code: self.exit_code,
        }
    }

    fn push_log(&mut self, stream: LogStream, chunk: &str) {
        let re = regexes();
        let clean = re.ansi.replace_all(chunk, "");
        for raw in clean.replace('\r', "").split('\n') {
            if raw.is_empty() {
                continue;
            }
            let line = LogLine { id: self.log_seq, time: now_ms(), stream, text: raw.to_string() };
            self.log_seq += 1;

            if self.detected_port.is_none() {
                for r in [&re.port_localhost, &re.port_loopback, &re.port_url] {
                    if let Some(c) = r.captures(raw) {
                        self.detected_port = c[1].parse().ok();
                        break;
                    }
                }
            }
            if self.status == ProcStatus::Starting && re.ready.is_match(raw) {
                self.status = ProcStatus::Running;
            }
            self.logs.push_back(line);
        }
        while self.logs.len() > MAX_LOG_LINES {
            self.logs.pop_front();
        }
    }
}

struct Regexes {
    ansi: Regex,
    port_localhost: Regex,
    port_loopback: Regex,
    port_url: Regex,
    ready: Regex,
}

fn regexes() -> &'static Regexes {
    static R: OnceLock<Regexes> = OnceLock::new();
    R.get_or_init(|| Regexes {
        ansi: Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07").unwrap(),
        port_localhost: Regex::new(r"localhost:(\d{2,5})").unwrap(),
        port_loopback: Regex::new(r"127\.0\.0\.1:(\d{2,5})").unwrap(),
        port_url: Regex::new(r"://[^\s:]+:(\d{4,5})").unwrap(),
        ready: Regex::new(r"(?i)(ready in|compiled|listening|local:|ready on|started server|running at)").unwrap(),
    })
}

pub struct ProcessManager {
    procs: Mutex<HashMap<String, Managed>>,
}

pub fn manager() -> &'static ProcessManager {
    static M: OnceLock<ProcessManager> = OnceLock::new();
    M.get_or_init(|| ProcessManager { procs: Mutex::new(HashMap::new()) })
}

pub struct StartOpts<'a> {
    pub key: &'a str,
    pub cwd: &'a str,
    pub pm: &'a str,
    pub script: &'a str,
    pub port: Option<u16>,
    pub extra_args: Vec<String>,
}

pub struct TaskOpts {
    pub key: String,
    pub project: String,
    pub label: String,
    pub kind: TaskKind,
    pub cwd: String,
    pub file: String,
    pub args: Vec<String>,
}

fn kill_group(pid: u32, sig: i32) {
    #[cfg(unix)]
    unsafe {
        // Negative pid targets the whole process group.
        if libc::kill(-(pid as i32), sig) != 0 {
            libc::kill(pid as i32, sig);
        }
    }
}

fn new_command(file: &str, args: &[String], cwd: &str) -> Command {
    let mut cmd = Command::new(file);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::exec::base_env(&mut cmd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd
}

impl ProcessManager {
    fn with<R>(&self, key: &str, f: impl FnOnce(&mut Managed) -> R) -> R {
        let mut map = self.procs.lock().unwrap();
        let p = map.entry(key.to_string()).or_insert_with(|| Managed::new(key));
        f(p)
    }

    /// Launch the child and wire its pipes and exit into the managed entry.
    fn launch(&'static self, key: String, gen: u64, mut cmd: Command, task: bool) {
        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                self.with(&key, |p| {
                    p.push_log(LogStream::System, &format!("Failed to start: {e}"));
                    p.status = ProcStatus::Crashed;
                    p.pid = None;
                    p.exit_code = Some(-1);
                    p.ended_at = Some(now_ms());
                });
                bg::repaint();
                return;
            }
        };
        let mut child = child;
        let pid = child.id();
        self.with(&key, |p| {
            p.pid = Some(pid);
            if task {
                p.status = ProcStatus::Running;
            }
        });

        for (pipe, stream) in [
            (child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>), LogStream::Stdout),
            (child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>), LogStream::Stderr),
        ] {
            let Some(mut pipe) = pipe else { continue };
            let key = key.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    match pipe.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let text = String::from_utf8_lossy(&buf[..n]).to_string();
                            manager().with(&key, |p| {
                                if p.generation == gen {
                                    p.push_log(stream, &text);
                                }
                            });
                            bg::repaint();
                        }
                    }
                }
            });
        }

        // Exit watcher owns the Child.
        let k = key.clone();
        std::thread::spawn(move || {
            let status = child.wait();
            manager().with(&k, |p| {
                if p.generation != gen {
                    return;
                }
                let (code, signal) = match &status {
                    Ok(s) => {
                        #[cfg(unix)]
                        {
                            use std::os::unix::process::ExitStatusExt;
                            (s.code(), s.signal())
                        }
                        #[cfg(not(unix))]
                        {
                            (s.code(), None::<i32>)
                        }
                    }
                    Err(_) => (None, None),
                };
                p.exit_code = code;
                p.pid = None;
                p.ended_at = Some(now_ms());
                let sig = signal.map(|s| format!(" (signal {s})")).unwrap_or_default();
                if task {
                    let ms = p.started_at.map(|s| now_ms() - s).unwrap_or(0);
                    if code == Some(0) {
                        p.push_log(
                            LogStream::System,
                            &format!("Finished successfully in {:.1}s.", ms as f64 / 1000.0),
                        );
                        p.status = ProcStatus::Stopped;
                    } else {
                        let why = match (signal, code) {
                            (Some(s), _) => format!("signal {s}"),
                            (_, Some(c)) => format!("exit code {c}"),
                            _ => "unknown".into(),
                        };
                        p.push_log(LogStream::System, &format!("Failed ({why})."));
                        p.status = ProcStatus::Crashed;
                    }
                } else {
                    let graceful = p.stopping || signal == Some(libc::SIGTERM) || code == Some(0) || code.is_none();
                    if graceful {
                        p.push_log(LogStream::System, &format!("Process stopped{sig}."));
                        p.status = ProcStatus::Stopped;
                    } else {
                        p.push_log(
                            LogStream::System,
                            &format!("Process crashed (exit code {}).", code.unwrap_or(-1)),
                        );
                        p.status = ProcStatus::Crashed;
                    }
                    p.started_at = None;
                }
            });
            bg::repaint();
        });
    }

    /// Start a dev server. A no-op while one is already up.
    pub fn start(&'static self, o: StartOpts) -> ProcessState {
        let mut args: Vec<String> = vec!["run".into(), o.script.into()];
        // npm/yarn/bun consume a "--" and forward the rest; pnpm forwards args
        // placed directly after the script and would pass a literal "--".
        if !o.extra_args.is_empty() {
            if o.pm != "pnpm" {
                args.push("--".into());
            }
            args.extend(o.extra_args.iter().cloned());
        }

        let gen = {
            let mut map = self.procs.lock().unwrap();
            let p = map.entry(o.key.to_string()).or_insert_with(|| Managed::new(o.key));
            if matches!(p.status, ProcStatus::Running | ProcStatus::Starting) && p.pid.is_some() {
                return p.state();
            }
            p.kind = TaskKind::Server;
            p.project = o.key.to_string();
            p.label = "dev".into();
            p.logs.clear();
            p.detected_port = None;
            p.exit_code = None;
            p.stopping = false;
            p.started_at = Some(now_ms());
            p.ended_at = None;
            p.status = ProcStatus::Starting;
            p.generation += 1;
            p.push_log(LogStream::System, &format!("$ {} {}  (in {})", o.pm, args.join(" "), o.cwd));
            p.generation
        };

        let mut cmd = new_command(o.pm, &args, o.cwd);
        if let Some(port) = o.port {
            // Most node dev servers honour PORT; the forwarded flag covers the rest.
            cmd.env("PORT", port.to_string());
        }
        self.launch(o.key.to_string(), gen, cmd, false);

        // Fallback: alive after a grace period with no "ready" line → running.
        let key = o.key.to_string();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(4));
            manager().with(&key, |p| {
                if p.generation == gen && p.status == ProcStatus::Starting && p.pid.is_some() {
                    p.status = ProcStatus::Running;
                }
            });
            bg::repaint();
        });

        self.state(o.key)
    }

    /// Start a long-lived service from an explicit argv (no package manager),
    /// with extra environment. Tracked as a server, so `stop_all` stops it on
    /// quit. A no-op while it is already up.
    pub fn start_service(
        &'static self,
        key: &str,
        label: &str,
        file: &str,
        args: &[String],
        cwd: &str,
        env: &[(String, String)],
    ) -> ProcessState {
        let gen = {
            let mut map = self.procs.lock().unwrap();
            let p = map.entry(key.to_string()).or_insert_with(|| Managed::new(key));
            if matches!(p.status, ProcStatus::Running | ProcStatus::Starting) && p.pid.is_some() {
                return p.state();
            }
            p.kind = TaskKind::Server;
            p.project = key.to_string();
            p.label = label.to_string();
            p.logs.clear();
            p.detected_port = None;
            p.exit_code = None;
            p.stopping = false;
            p.started_at = Some(now_ms());
            p.ended_at = None;
            p.status = ProcStatus::Starting;
            p.generation += 1;
            p.push_log(LogStream::System, &format!("$ {} {}  (in {})", file, args.join(" "), cwd));
            p.generation
        };
        let mut cmd = new_command(file, args, cwd);
        for (k, v) in env {
            cmd.env(k, v);
        }
        self.launch(key.to_string(), gen, cmd, false);
        let key_owned = key.to_string();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(4));
            manager().with(&key_owned, |p| {
                if p.generation == gen && p.status == ProcStatus::Starting && p.pid.is_some() {
                    p.status = ProcStatus::Running;
                }
            });
            bg::repaint();
        });
        self.state(key)
    }

    /// SIGTERM the group, escalating to SIGKILL after 5s. Returns at once.
    pub fn stop(&'static self, key: &str) {
        let target = self.with(key, |p| {
            let Some(pid) = p.pid else {
                if p.kind == TaskKind::Server {
                    p.status = ProcStatus::Stopped;
                }
                return None;
            };
            p.stopping = true;
            p.push_log(LogStream::System, "Stopping…");
            Some((pid, p.generation))
        });
        let Some((pid, gen)) = target else { return };
        kill_group(pid, libc::SIGTERM);
        let key = key.to_string();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(5));
            let alive = manager().with(&key, |p| p.generation == gen && p.pid == Some(pid));
            if alive {
                kill_group(pid, libc::SIGKILL);
            }
        });
        bg::repaint();
    }

    pub fn state(&self, key: &str) -> ProcessState {
        let map = self.procs.lock().unwrap();
        map.get(key).map(|p| p.state()).unwrap_or(ProcessState {
            status: ProcStatus::Stopped,
            pid: None,
            started_at: None,
            detected_port: None,
            exit_code: None,
            log_count: 0,
        })
    }

    /// Run a one-shot command with output streamed into a log buffer.
    /// Re-running a task still in flight is refused.
    pub fn run_task(&'static self, o: TaskOpts) -> Result<(), String> {
        let gen = {
            let mut map = self.procs.lock().unwrap();
            let p = map.entry(o.key.clone()).or_insert_with(|| Managed::new(&o.key));
            if p.pid.is_some() {
                return Err(format!("\"{}\" is already running", o.label));
            }
            p.project = o.project.clone();
            p.label = o.label.clone();
            p.kind = o.kind;
            p.logs.clear();
            p.exit_code = None;
            p.ended_at = None;
            p.stopping = false;
            p.started_at = Some(now_ms());
            p.status = ProcStatus::Starting;
            p.generation += 1;
            p.push_log(LogStream::System, &format!("$ {} {}", o.file, o.args.join(" ")));
            p.generation
        };
        let cmd = new_command(&o.file, &o.args, &o.cwd);
        self.launch(o.key, gen, cmd, true);
        Ok(())
    }

    pub fn tasks(&self, project: Option<&str>) -> Vec<TaskView> {
        let map = self.procs.lock().unwrap();
        let mut out: Vec<TaskView> = map
            .iter()
            .filter(|(_, p)| p.kind != TaskKind::Server)
            .filter(|(_, p)| project.map(|n| p.project == n).unwrap_or(true))
            .map(|(k, p)| p.task_view(k))
            .collect();
        out.sort_by(|a, b| b.started_at.unwrap_or(0).cmp(&a.started_at.unwrap_or(0)));
        out
    }

    pub fn task_view(&self, key: &str) -> Option<TaskView> {
        let map = self.procs.lock().unwrap();
        map.get(key).filter(|p| p.kind != TaskKind::Server).map(|p| p.task_view(key))
    }

    /// Lines with id > `after`, plus whether the buffer was reset (so a
    /// viewer holding stale lines knows to drop them).
    pub fn logs_since(&self, key: &str, after: Option<u64>) -> Vec<LogLine> {
        let map = self.procs.lock().unwrap();
        let Some(p) = map.get(key) else { return vec![] };
        match after {
            None => p.logs.iter().cloned().collect(),
            Some(a) => p.logs.iter().filter(|l| l.id > a).cloned().collect(),
        }
    }

    pub fn first_log_id(&self, key: &str) -> Option<u64> {
        self.procs.lock().unwrap().get(key).and_then(|p| p.logs.front().map(|l| l.id))
    }

    pub fn running_servers(&self) -> usize {
        self.procs
            .lock()
            .unwrap()
            .iter()
            // DevDeck's own sidecars are not the user's dev servers.
            .filter(|(k, p)| p.kind == TaskKind::Server && p.pid.is_some() && !k.starts_with(SERVICE_KEY_PREFIX))
            .count()
    }

    /// Stop every dev server (on quit). One-shot tasks are left to finish —
    /// killing a push mid-flight is worse than letting it complete.
    pub fn stop_all(&self) {
        let map = self.procs.lock().unwrap();
        for p in map.values() {
            if p.kind == TaskKind::Server {
                if let Some(pid) = p.pid {
                    kill_group(pid, libc::SIGTERM);
                }
            }
        }
    }
}

/// Prefix for keys of services DevDeck runs for itself (see `sidecars.rs`).
pub const SERVICE_KEY_PREFIX: &str = "devdeck-service:";

/// Key for a one-shot task. Opaque: never parsed back into its parts.
pub fn task_key(project_path: &str, kind: &str, label: &str) -> String {
    format!("{project_path} {kind} {label}")
}
