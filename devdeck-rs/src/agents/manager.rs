//! Agent session manager: spawns provider CLIs, feeds their JSONL through
//! the adapter, settles the verdict and archives runs to disk.
//!
//! Durability: every stream line is appended to `agents/<id>.jsonl` as it
//! arrives, and the session snapshot `agents/<id>.json` is rewritten at start,
//! every few seconds while the run is live, and at exit. A snapshot that is
//! still live on the next launch belongs to a run DevDeck lost (crash, force
//! quit); `recover_interrupted` rebuilds it from its log and marks it
//! Interrupted so it can be resumed.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use super::adapters::{self, Adapter, Sink};
use super::providers::{build_spawn, SpawnExtras};
use super::noon;
use super::transcripts;
use super::types::*;
use crate::bg;
use crate::util::{now_ms, truncate};

/// Noon tasks that no transcript already shows, as sessions.
fn noon_sessions() -> Vec<AgentSession> {
    noon::sessions(&transcripts::cwds(), &|path| transcripts::project_of(path))
}

const MAX_RAW: usize = 1500;
/// Finished runs held in memory. Older ones stay on disk.
const MAX_SESSIONS: usize = 60;
/// How often a live run's snapshot is rewritten.
const SNAPSHOT_EVERY_MS: i64 = 5_000;

/// DevDeck's own runs in flight. Kept as a counter so the rail and tab bar
/// can read it every frame without locking every session.
static OWN_LIVE: AtomicUsize = AtomicUsize::new(0);

#[derive(Default)]
pub struct StartOpts {
    pub provider: Provider,
    pub project: String,
    pub cwd: String,
    pub prompt: String,
    pub mode: Mode,
    pub resume: Option<String>,
    pub resumed_from: Option<String>,
    pub model: Option<String>,
    pub budget_usd: Option<f64>,
    /// Extra system instructions, not shown as part of the prompt.
    pub instructions: Option<String>,
    pub mission_id: Option<String>,
    pub step_id: Option<String>,
    pub worktree: Option<WorktreeRef>,
    /// Advisor and subagents (Claude only; ignored for other CLIs). Its
    /// main model is used when `model` is empty.
    pub setup: Option<super::setup::AgentSetup>,
    /// The orchestrator run this one works for.
    pub parent_run: Option<String>,
}

struct Live {
    session: AgentSession,
    adapter: Box<dyn Adapter>,
    pid: Option<u32>,
    raw: VecDeque<(String, i64)>,
    stdout_buf: String,
    stderr_buf: String,
    stderr_text: String,
    cancelled: bool,
    /// Bumped on every mutation so the UI re-clones only when changed.
    version: u64,
    /// Append-only event log; None if it could not be opened.
    log: Option<std::fs::File>,
    saved_at: i64,
}

impl Live {
    fn feed(&mut self, line: &str) {
        let at = now_ms();
        self.raw.push_back((line.to_string(), at));
        while self.raw.len() > MAX_RAW {
            self.raw.pop_front();
        }
        self.log_line(LOG_OUT, line, at);
        let mut sink = Sink { s: &mut self.session };
        self.adapter.line(line, &mut sink);
        self.version += 1;
    }

    fn log_line(&mut self, kind: &str, line: &str, at: i64) {
        if let Some(f) = self.log.as_mut() {
            let rec = serde_json::json!({ "t": at, "k": kind, "l": line });
            if writeln!(f, "{rec}").is_err() {
                self.log = None;
            }
        }
    }

    /// A snapshot to write, when one is due.
    fn snapshot_due(&mut self) -> Option<AgentSession> {
        let now = now_ms();
        if now - self.saved_at < SNAPSHOT_EVERY_MS {
            return None;
        }
        self.saved_at = now;
        Some(self.session.clone())
    }
}

const LOG_OUT: &str = "o";
const LOG_ERR: &str = "e";

fn log_path(id: &str) -> std::path::PathBuf {
    store_dir().join(format!("{id}.jsonl"))
}

fn open_log(id: &str) -> Option<std::fs::File> {
    let dir = store_dir();
    std::fs::create_dir_all(&dir).ok()?;
    std::fs::OpenOptions::new().create(true).append(true).open(log_path(id)).ok()
}

/// One record of a run's event log.
struct LogRec {
    at: i64,
    stderr: bool,
    line: String,
}

/// Every record in a run's event log, oldest first. Torn trailing lines (a
/// crash mid-write) are skipped.
fn read_log(id: &str) -> Vec<LogRec> {
    let Ok(raw) = std::fs::read_to_string(log_path(id)) else { return vec![] };
    raw.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|v| {
            Some(LogRec {
                at: v.get("t")?.as_i64()?,
                stderr: v.get("k")?.as_str()? == LOG_ERR,
                line: v.get("l")?.as_str()?.to_string(),
            })
        })
        .collect()
}

pub struct AgentManager {
    live: Mutex<HashMap<String, Arc<Mutex<Live>>>>,
}

pub fn agents() -> &'static AgentManager {
    static M: OnceLock<AgentManager> = OnceLock::new();
    M.get_or_init(|| AgentManager { live: Mutex::new(HashMap::new()) })
}

fn store_dir() -> std::path::PathBuf {
    crate::config::data_dir().join("agents")
}

pub const MAX_PROMPT: usize = 20_000;

impl AgentManager {
    fn entry(&self, id: &str) -> Option<Arc<Mutex<Live>>> {
        self.live.lock().unwrap().get(id).cloned()
    }

    /// Validate and launch a run. Refuses up front when the CLI is known not
    /// to be runnable, instead of a session that dies seconds in.
    pub fn start(&'static self, o: StartOpts) -> Result<String, String> {
        let prompt = o.prompt.trim().to_string();
        if prompt.is_empty() {
            return Err("A prompt is required".into());
        }
        if prompt.chars().count() > MAX_PROMPT {
            return Err(format!("Prompt is too long (max {MAX_PROMPT} characters)"));
        }
        let info = super::providers::providers(false).into_iter().find(|p| p.id == o.provider);
        match &info {
            Some(i) if !i.installed => return Err(i.reason.clone().unwrap_or_else(|| format!("{} is not installed", o.provider.id()))),
            Some(i) if !i.ready => return Err(i.reason.clone().unwrap_or_else(|| "Provider is not ready".into())),
            None => return Err(format!("{} is not installed", o.provider.id())),
            _ => {}
        }

        let setup = o.setup.clone().filter(|_| super::setup::supports_agents(o.provider));
        let model = o.model.clone().filter(|m| !m.trim().is_empty()).or_else(|| setup.as_ref().and_then(|s| s.model.clone()));
        let launch = setup.as_ref().map(|s| s.claude_launch()).unwrap_or_default();
        let instructions = [o.instructions.clone(), launch.instructions.clone()]
            .into_iter()
            .flatten()
            .filter(|i| !i.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");

        let id = uuid::Uuid::new_v4().to_string();
        let session = AgentSession {
            id: id.clone(),
            provider: o.provider,
            project: o.project.clone(),
            cwd: o.cwd.clone(),
            prompt: prompt.clone(),
            status: AgentStatus::Starting,
            mode: Some(o.mode),
            resumed_from: o.resumed_from.clone(),
            source: Source::DevDeck,
            provider_session_id: None,
            model: model.clone(),
            started_at: now_ms(),
            ended_at: None,
            exit_code: None,
            result: None,
            error: None,
            usage: Usage::default(),
            nodes: vec![],
            tool_calls: vec![],
            messages: vec![],
            ext: RunExt {
                budget_usd: o.budget_usd.filter(|b| *b > 0.0),
                requested_model: model.clone(),
                mission_id: o.mission_id.clone(),
                step_id: o.step_id.clone(),
                worktree: o.worktree.clone(),
                agent_setup: setup.clone(),
                noon: None,
                parent_run: o.parent_run.clone(),
            },
        };
        let mut adapter = adapters::create(o.provider);
        let mut session = session;
        adapter.init(&mut Sink { s: &mut session });

        let live = Arc::new(Mutex::new(Live {
            session,
            adapter,
            pid: None,
            raw: VecDeque::new(),
            stdout_buf: String::new(),
            stderr_buf: String::new(),
            stderr_text: String::new(),
            cancelled: false,
            version: 0,
            log: open_log(&id),
            saved_at: 0,
        }));
        self.live.lock().unwrap().insert(id.clone(), live.clone());
        OWN_LIVE.fetch_add(1, Ordering::Relaxed);

        // What the run may do without asking (agents/access.rs). A "Just
        // look" run gets only the read-only defaults; a "Make changes" run
        // gets the project's rules, and asks you live for anything else.
        let claude = o.provider == Provider::Claude;
        let rules = claude.then(|| super::access::load(&o.project, &o.cwd));
        let mut allowed: Vec<String> = match (o.mode, &rules) {
            (Mode::Plan, Some(_)) => super::access::READ_ONLY.iter().map(|r| r.to_string()).collect(),
            (Mode::Edit, Some(r)) => r.allow_patterns(),
            _ => vec![],
        };
        let mut disallowed = launch.disallowed.clone();
        if let (Mode::Edit, Some(r)) = (o.mode, &rules) {
            disallowed.extend(r.deny.iter().cloned());
        }
        let ask_live = o.mode == Mode::Edit && rules.as_ref().map(|r| r.ask_live).unwrap_or(false);
        if launch.gemini.is_some() {
            // The worker tool is pre-approved so a headless run can call it.
            allowed.push(super::setup::GEMINI_TOOL.to_string());
        }
        let needs_server = launch.gemini.is_some() || ask_live;
        let extras = SpawnExtras {
            model,
            budget_usd: o.budget_usd,
            instructions: (!instructions.is_empty()).then_some(instructions),
            agents_json: launch.agents_json.clone(),
            disallowed,
            mcp_config: needs_server.then(|| crate::orch::bridge::mcp_config(&id, launch.gemini.is_some())).flatten(),
            allowed,
            permission_tool: ask_live.then(|| crate::orch::bridge::APPROVE_TOOL.to_string()),
        };
        let spec = build_spawn(o.provider, &prompt, &o.cwd, o.mode, o.resume.as_deref(), &extras);
        let mut cmd = Command::new(&spec.file);
        cmd.args(&spec.args)
            .current_dir(&o.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        crate::exec::base_env(&mut cmd);
        for (k, v) in &launch.env {
            cmd.env(k, v);
        }
        if needs_server {
            // A delegation blocks until its worker finishes, and an approval
            // until you answer: give either an hour.
            cmd.env("MCP_TOOL_TIMEOUT", "3600000");
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let session = {
                    let mut l = live.lock().unwrap();
                    l.session.error = Some(format!("Failed to start {}: {e}", spec.file));
                    settle(&mut l, Some(AgentStatus::Failed), None);
                    l.session.clone()
                };
                persist(&session);
                return Ok(id);
            }
        };

        // First snapshot before any output, so a crash in the first seconds
        // still leaves a record that the next launch can recover.
        let first = {
            let mut l = live.lock().unwrap();
            l.pid = Some(child.id());
            l.session.status = AgentStatus::Running;
            l.version += 1;
            l.saved_at = now_ms();
            l.session.clone()
        };
        persist(&first);

        let out = child.stdout.take();
        let err = child.stderr.take();
        let lo = live.clone();
        let t_out = std::thread::spawn(move || {
            let Some(mut out) = out else { return };
            let mut buf = [0u8; 16384];
            loop {
                match out.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let chunk = String::from_utf8_lossy(&buf[..n]).to_string();
                        let mut l = lo.lock().unwrap();
                        l.stdout_buf.push_str(&chunk);
                        // JSONL: keep the trailing partial line buffered.
                        while let Some(i) = l.stdout_buf.find('\n') {
                            let line: String = l.stdout_buf.drain(..=i).collect();
                            let line = line.trim_end_matches(['\n', '\r']);
                            if !line.trim().is_empty() {
                                l.feed(line);
                            }
                        }
                        let snap = l.snapshot_due();
                        drop(l);
                        if let Some(s) = snap {
                            persist(&s);
                        }
                        bg::repaint();
                    }
                }
            }
        });
        let le = live.clone();
        let t_err = std::thread::spawn(move || {
            let Some(mut err) = err else { return };
            let mut buf = [0u8; 8192];
            loop {
                match err.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let chunk = String::from_utf8_lossy(&buf[..n]).to_string();
                        let mut l = le.lock().unwrap();
                        l.stderr_text = truncate(&(l.stderr_text.clone() + &chunk), 4000);
                        l.stderr_buf.push_str(&chunk);
                        while let Some(i) = l.stderr_buf.find('\n') {
                            let line: String = l.stderr_buf.drain(..=i).collect();
                            let line = line.trim_end();
                            if !line.is_empty() {
                                let at = now_ms();
                                l.log_line(LOG_ERR, line, at);
                                let entry = (format!("stderr: {line}"), at);
                                l.raw.push_back(entry);
                                while l.raw.len() > MAX_RAW {
                                    l.raw.pop_front();
                                }
                                l.version += 1;
                            }
                        }
                    }
                }
            }
        });

        let lw = live.clone();
        std::thread::spawn(move || {
            let status = child.wait();
            let _ = t_out.join();
            let _ = t_err.join();
            let code = status.ok().and_then(|s| s.code());
            let session = {
                let mut l = lw.lock().unwrap();
                let rest = std::mem::take(&mut l.stdout_buf);
                if !rest.trim().is_empty() {
                    l.feed(rest.trim());
                }
                l.pid = None;
                let mut adapter = std::mem::replace(&mut l.adapter, Box::new(adapters::Codex::default()));
                adapter.close(code, &mut Sink { s: &mut l.session });
                l.adapter = adapter;
                let forced = l.cancelled.then_some(AgentStatus::Cancelled);
                settle(&mut l, forced, code);
                l.session.clone()
            };
            persist(&session);
            agents().trim();
            bg::repaint();
        });

        Ok(id)
    }

    pub fn cancel(&self, id: &str) -> bool {
        let Some(e) = self.entry(id) else { return false };
        let pid = {
            let mut l = e.lock().unwrap();
            let Some(pid) = l.pid else { return false };
            l.cancelled = true;
            pid
        };
        kill(pid, libc::SIGTERM);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(4));
            if e.lock().unwrap().pid == Some(pid) {
                kill(pid, libc::SIGKILL);
            }
        });
        true
    }

    fn trim(&self) {
        let mut map = self.live.lock().unwrap();
        let mut finished: Vec<(String, i64)> = map
            .iter()
            .filter_map(|(k, v)| {
                let l = v.lock().unwrap();
                l.session.ended_at.map(|e| (k.clone(), e))
            })
            .collect();
        finished.sort_by_key(|(_, e)| *e);
        while finished.len() > MAX_SESSIONS {
            let (k, _) = finished.remove(0);
            map.remove(&k);
        }
    }

    /// (version, session clone) for a live session.
    pub fn snapshot(&self, id: &str) -> Option<(u64, AgentSession)> {
        if transcripts::is_terminal(id) {
            return transcripts::snapshot(id);
        }
        if noon::is_noon(id) {
            return noon_sessions().into_iter().find(|s| s.id == id).map(|s| (noon::version(), s));
        }
        let e = self.entry(id)?;
        let l = e.lock().unwrap();
        Some((l.version, l.session.clone()))
    }

    pub fn version(&self, id: &str) -> Option<u64> {
        if transcripts::is_terminal(id) {
            return transcripts::version(id);
        }
        if noon::is_noon(id) {
            return Some(noon::version());
        }
        self.entry(id).map(|e| e.lock().unwrap().version)
    }

    /// The raw stream: from memory for runs of this session, otherwise from
    /// the run's event log (the last MAX_RAW lines).
    pub fn raw(&self, id: &str) -> Vec<(String, i64)> {
        if let Some(e) = self.entry(id) {
            return e.lock().unwrap().raw.iter().cloned().collect();
        }
        let recs = read_log(id);
        let skip = recs.len().saturating_sub(MAX_RAW);
        recs.into_iter()
            .skip(skip)
            .map(|r| (if r.stderr { format!("stderr: {}", r.line) } else { r.line }, r.at))
            .collect()
    }

    /// Whether a run has an event log on disk (runs from before logging, and
    /// terminal sessions, do not).
    pub fn has_log(&self, id: &str) -> bool {
        log_path(id).exists()
    }

    /// Live session, or the archived copy on disk.
    pub fn load(&self, id: &str) -> Option<AgentSession> {
        if transcripts::is_terminal(id) {
            return transcripts::get(id);
        }
        if noon::is_noon(id) {
            return noon_sessions().into_iter().find(|s| s.id == id);
        }
        if let Some((_, s)) = self.snapshot(id) {
            return Some(s);
        }
        let raw = std::fs::read_to_string(store_dir().join(format!("{id}.json"))).ok()?;
        serde_json::from_str(&raw).ok()
    }

    pub fn list(&self, project: Option<&str>) -> Vec<SessionSummary> {
        let map = self.live.lock().unwrap();
        let mut out: Vec<SessionSummary> = map
            .values()
            .map(|e| SessionSummary::of(&e.lock().unwrap().session))
            .filter(|s| project.map(|p| s.project == p).unwrap_or(true))
            .collect();
        out.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        out
    }

    /// Runs in flight: DevDeck's own, plus terminal sessions mid-turn.
    /// Two atomic reads, so it is safe to call every frame.
    pub fn live_count(&self) -> usize {
        OWN_LIVE.load(Ordering::Relaxed) + transcripts::live_count()
    }

    /// DevDeck's own live runs per project. Locks every session, so callers
    /// poll it rather than calling it every frame.
    pub fn live_by_project(&self) -> HashMap<String, usize> {
        let mut out = HashMap::new();
        for e in self.live.lock().unwrap().values() {
            let l = e.lock().unwrap();
            if l.session.status.live() {
                *out.entry(l.session.project.clone()).or_insert(0) += 1;
            }
        }
        out
    }

    /// Rebuild runs that were live when DevDeck last stopped. Their snapshot
    /// says running, but no process of this launch owns them. Each is
    /// replayed from its event log (newer than the snapshot) when there is
    /// one, then marked Interrupted. Returns how many were recovered.
    pub fn recover_interrupted(&self) -> usize {
        let Ok(entries) = std::fs::read_dir(store_dir()) else { return 0 };
        let mut n = 0;
        for e in entries.flatten() {
            let path = e.path();
            if path.extension().map(|x| x != "json").unwrap_or(true) {
                continue;
            }
            let Some(snap) = std::fs::read_to_string(&path).ok().and_then(|raw| serde_json::from_str::<AgentSession>(&raw).ok()) else {
                continue;
            };
            if !snap.status.live() || snap.ended_at.is_some() || self.entry(&snap.id).is_some() {
                continue;
            }
            let log = read_log(&snap.id);
            let s = rebuild_interrupted(snap, &log);
            // A run started by this launch in the meantime is never touched.
            if self.entry(&s.id).is_none() {
                persist(&s);
                n += 1;
            }
        }
        n
    }

    /// Provider session ids of every run DevDeck launched. Each also leaves
    /// a Claude Code transcript, which must not be listed a second time.
    pub fn launched_ids(&self) -> std::collections::HashSet<String> {
        let mut ids: std::collections::HashSet<String> =
            self.live.lock().unwrap().values().filter_map(|e| e.lock().unwrap().session.provider_session_id.clone()).collect();
        ids.extend(archived(200).iter().filter_map(|s| s.provider_session_id.clone()));
        ids
    }

    /// Live sessions merged with on-disk history, the in-memory copy winning,
    /// then the terminal sessions read from Claude Code's transcripts.
    pub fn history(&self, project: Option<&str>) -> Vec<SessionSummary> {
        let mut live = self.list(project);
        let seen: std::collections::HashSet<String> = live.iter().map(|s| s.id.clone()).collect();
        for s in archived(200) {
            if !seen.contains(&s.id) && project.map(|p| s.project == p).unwrap_or(true) {
                live.push(SessionSummary::of(&s));
            }
        }
        live.extend(transcripts::summaries().into_iter().filter(|s| project.map(|p| s.project == p).unwrap_or(true)));
        live.extend(noon_sessions().iter().map(SessionSummary::of).filter(|s| project.map(|p| s.project == p).unwrap_or(true)));
        live.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        live
    }

    /// Every session in memory plus recent archives, for the activity graph.
    pub fn all_for_graph(&self) -> Vec<AgentSession> {
        let map = self.live.lock().unwrap();
        let mut out: Vec<AgentSession> = map.values().map(|e| e.lock().unwrap().session.clone()).collect();
        drop(map);
        let seen: std::collections::HashSet<String> = out.iter().map(|s| s.id.clone()).collect();
        for s in archived_sessions(MAX_SESSIONS) {
            if !seen.contains(&s.id) {
                out.push(s);
            }
        }
        out.extend(transcripts::recent(MAX_SESSIONS));
        out.extend(noon_sessions());
        out
    }

    pub fn cancel_all(&self) {
        let ids: Vec<String> = self.live.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.cancel(&id);
        }
    }
}

fn kill(pid: u32, sig: i32) {
    #[cfg(unix)]
    unsafe {
        if libc::kill(-(pid as i32), sig) != 0 {
            libc::kill(pid as i32, sig);
        }
    }
}

fn settle(l: &mut Live, forced: Option<AgentStatus>, code: Option<i32>) {
    let s = &mut l.session;
    if s.ended_at.is_some() {
        return;
    }
    OWN_LIVE.fetch_sub(1, Ordering::Relaxed);
    s.ended_at = Some(now_ms());
    s.exit_code = code;
    if let Some(f) = forced {
        s.status = f;
    } else if s.status.live() {
        s.status = if code == Some(0) { AgentStatus::Succeeded } else { AgentStatus::Failed };
    }
    // A bare "Run ended: <subtype>" from the result event says less than the
    // CLI's own stderr (a bad --resume id, an auth or billing failure).
    let generic = s.error.as_deref().map(|e| e.starts_with("Run ended:")).unwrap_or(false);
    if generic && !l.stderr_text.trim().is_empty() {
        s.error = None;
    }
    if s.status == AgentStatus::Failed && s.error.is_none() {
        // The CLI's own stderr is where auth and billing failures appear.
        let e = l.stderr_text.trim();
        s.error = Some(if e.is_empty() {
            format!("Exited with code {}", code.map(|c| c.to_string()).unwrap_or_else(|| "null".into()))
        } else {
            e.to_string()
        });
    }
    let ok = s.status == AgentStatus::Succeeded;
    let end = s.ended_at;
    for n in s.nodes.iter_mut().filter(|n| n.status == NodeStatus::Running) {
        n.status = if ok { NodeStatus::Done } else { NodeStatus::Failed };
        n.ended_at = end;
        n.activity = None;
    }
    l.version += 1;
}

/// Replay a lost run's log through a fresh adapter and close it out as
/// Interrupted. Without a log the snapshot is kept as it was.
fn rebuild_interrupted(snap: AgentSession, log: &[LogRec]) -> AgentSession {
    let has_out = log.iter().any(|r| !r.stderr);
    let mut s = snap.clone();
    let mut adapter = adapters::create(s.provider);
    if has_out {
        s.nodes.clear();
        s.tool_calls.clear();
        s.messages.clear();
        s.usage = Usage::default();
        adapter.init(&mut Sink { s: &mut s });
        for r in log.iter().filter(|r| !r.stderr) {
            adapter.line(&r.line, &mut Sink { s: &mut s });
        }
    }
    // Close every open tool call and node the way a dead process would.
    adapter.close(None, &mut Sink { s: &mut s });
    let last = log.last().map(|r| r.at).unwrap_or(snap.started_at);
    s.ended_at = Some(last.max(s.started_at));
    for n in s.nodes.iter_mut().filter(|n| n.status == NodeStatus::Running) {
        n.status = NodeStatus::Failed;
        n.ended_at = s.ended_at;
        n.activity = None;
    }
    for c in s.tool_calls.iter_mut().filter(|c| c.status == ToolStatus::Running) {
        c.status = ToolStatus::Error;
        c.ended_at = s.ended_at;
        c.result = Some("Run interrupted".into());
    }
    // The provider may have reported its verdict before DevDeck died (the
    // final result event is in the log); the adapter already applied it.
    let reported = has_out && log.iter().any(|r| !r.stderr && r.line.contains("\"type\":\"result\""));
    if !reported || s.status.live() {
        s.status = AgentStatus::Interrupted;
        s.error = Some("DevDeck stopped while this run was in flight. Resume continues the same conversation.".into());
    }
    // Keep the provider session id the snapshot had if the replay found none.
    if s.provider_session_id.is_none() {
        s.provider_session_id = snap.provider_session_id;
    }
    s
}

/// Atomic write: a crash mid-write must not leave a truncated snapshot.
fn persist(s: &AgentSession) {
    let dir = store_dir();
    if std::fs::create_dir_all(&dir).is_ok() {
        if let Ok(json) = serde_json::to_string(s) {
            let tmp = dir.join(format!(".{}.json.tmp", s.id));
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, dir.join(format!("{}.json", s.id)));
            }
        }
    }
}

type ArchiveCache = HashMap<std::path::PathBuf, (std::time::SystemTime, Arc<AgentSession>)>;

/// Sessions on disk, newest first, as owned copies.
pub fn archived_sessions(limit: usize) -> Vec<AgentSession> {
    archived(limit).iter().map(|s| (**s).clone()).collect()
}

/// Sessions on disk, newest first. Parsed files are cached by mtime, so the
/// Runs list and the graph can poll without re-reading the whole archive.
fn archived(limit: usize) -> Vec<Arc<AgentSession>> {
    static CACHE: OnceLock<Mutex<ArchiveCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let Ok(entries) = std::fs::read_dir(store_dir()) else { return vec![] };
    let mut files: Vec<(std::time::SystemTime, std::path::PathBuf)> = entries
        .flatten()
        .filter(|e| e.path().extension().map(|x| x == "json").unwrap_or(false))
        .map(|e| (e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), e.path()))
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files.truncate(limit * 2);
    let mut c = cache.lock().unwrap();
    let mut out: Vec<Arc<AgentSession>> = Vec::new();
    for (mtime, path) in files {
        let hit = c.get(&path).filter(|(m, _)| *m == mtime).map(|(_, s)| s.clone());
        let session = match hit {
            Some(s) => s,
            None => {
                let Some(s) = std::fs::read_to_string(&path).ok().and_then(|raw| serde_json::from_str::<AgentSession>(&raw).ok()) else {
                    continue;
                };
                let s = Arc::new(s);
                c.insert(path, (mtime, s.clone()));
                s
            }
        };
        out.push(session);
    }
    out.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    out.truncate(limit);
    out
}

#[cfg(test)]
mod tests {
    /// Point DEVDECK_TEST_LEGACY at a web-app `.devdeck` folder to check that
    /// every archived session and design graph it wrote still deserialises.
    #[test]
    fn legacy_files_deserialise() {
        let Ok(dir) = std::env::var("DEVDECK_TEST_LEGACY") else { return };
        let root = std::path::Path::new(&dir);
        let mut n = 0;
        for e in std::fs::read_dir(root.join("agents")).unwrap().flatten() {
            let raw = std::fs::read_to_string(e.path()).unwrap();
            let s: Result<super::AgentSession, _> = serde_json::from_str(&raw);
            assert!(s.is_ok(), "{}: {:?}", e.path().display(), s.err());
            n += 1;
        }
        for e in std::fs::read_dir(root.join("design")).unwrap().flatten() {
            let raw = std::fs::read_to_string(e.path()).unwrap();
            let g: Result<crate::design::DesignGraph, _> = serde_json::from_str(&raw);
            assert!(g.is_ok(), "{}: {:?}", e.path().display(), g.err());
            n += 1;
        }
        eprintln!("deserialised {n} legacy files");
    }
}
