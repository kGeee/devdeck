//! Terminal sessions: Claude Code runs that DevDeck did not launch.
//!
//! Claude Code keeps a JSONL transcript per session under
//! `~/.claude/projects/<cwd-slug>/<session-id>.jsonl`, with each subagent's
//! own conversation beside it in `<session-id>/subagents/agent-<id>.jsonl`.
//! This module reads those into the same `AgentSession` model the adapters
//! produce, so work done in a terminal or the desktop app shows up in Runs
//! and the Graph next to the runs launched from here.
//!
//! Read-only and incremental. Transcripts are append-only and some reach
//! hundreds of megabytes, so each file is parsed once and after that only its
//! new bytes are. The UI never waits on a parse: it reads the last published
//! view, which a background refresh replaces session by session.

use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::adapters::{new_call, root_node, ROOT};
use super::tools::{activity_for, preview};
use super::types::*;
use crate::util::{basename, first_line, home, now_ms};

pub const ID_PREFIX: &str = "term-";

/// Transcripts untouched for longer than this are not read at all.
const MAX_AGE: Duration = Duration::from_secs(60 * 24 * 3600);
const MAX_SESSIONS: usize = 200;
/// A session mid-turn counts as live while its files were written this
/// recently. Long enough to cover a slow build, short enough that a session
/// abandoned mid-turn stops pulsing.
const LIVE_WINDOW_MS: i64 = 10 * 60 * 1000;
const MAX_MESSAGES: usize = 800;
const MAX_TEXT: usize = 20_000;
const MAX_PROMPT: usize = 2_000;
/// Enough of a tool result to cut a preview from, without flattening a
/// megabyte of file contents to get there.
const RESULT_HEAD: usize = 1_600;

/// agent-log's summarizer used to run `claude -p` from inside project
/// folders, leaving hundreds of one-shot transcripts that are not anyone's
/// work. They all open with this line.
const SUMMARIZER_PROMPT: &str = "=== BEGIN MANIFEST ===";
const CONTINUED: &str = "This session is being continued from a previous conversation";
const INTERRUPTED: &str = "[Request interrupted";

fn st<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(|x| x.as_str())
}

fn flag(v: &Value, k: &str) -> bool {
    v.get(k) == Some(&Value::Bool(true))
}

fn num(v: &Value, k: &str) -> i64 {
    v.get(k).and_then(|x| x.as_f64()).map(|f| f as i64).unwrap_or(0)
}

fn parse_ts(ts: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(ts).ok().map(|t| t.timestamp_millis())
}

fn capped(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &text[..i]),
        None => text.to_string(),
    }
}

fn add(total: &mut Usage, u: &Usage) {
    total.input_tokens += u.input_tokens;
    total.output_tokens += u.output_tokens;
    total.cache_read_tokens += u.cache_read_tokens;
    total.cache_creation_tokens += u.cache_creation_tokens;
}

/// Cheap pre-filter. Most of a transcript's bytes are bookkeeping records
/// (request snapshots, attachments) that are never worth a JSON parse.
fn relevant(line: &[u8]) -> bool {
    let Ok(s) = std::str::from_utf8(line) else { return true };
    s.match_indices("\"type\":\"").any(|(i, m)| {
        let rest = &s[i + m.len()..];
        rest.starts_with("user\"") || rest.starts_with("assistant\"")
    })
}

/* ── One file's read position ──────────────────────────────────────────── */

struct Cursor {
    offset: u64,
    /// The agent-tree node this file's activity belongs to.
    node: String,
    /// The last thing in the file is unanswered: a prompt, a tool call or a
    /// tool result, rather than a finished assistant turn.
    mid_turn: bool,
    last_at: i64,
    /// Usage of the API message still being written. Its records each
    /// repeat the running figure, so only the last one counts.
    pending: Option<(String, Usage)>,
}

impl Cursor {
    fn new(node: &str) -> Self {
        Self { offset: 0, node: node.to_string(), mid_turn: false, last_at: 0, pending: None }
    }
}

/* ── One session, built up record by record ────────────────────────────── */

struct Builder {
    s: AgentSession,
    files: HashMap<PathBuf, Cursor>,
    /// Tool calls awaiting a result: id → (owning node, is a delegation).
    open: HashMap<String, (String, bool)>,
    /// Subagent id → the tool call that spawned it, learned from results.
    agent_calls: HashMap<String, String>,
    usage: Usage,
    api_error: Option<String>,
    junk: bool,
    seq: u64,
    dirty: bool,
}

impl Builder {
    fn new(session_id: &str) -> Self {
        let mut root = root_node("Claude Code");
        root.started_at = 0;
        Self {
            s: AgentSession {
                id: format!("{ID_PREFIX}{session_id}"),
                provider: Provider::Claude,
                project: String::new(),
                cwd: String::new(),
                prompt: String::new(),
                status: AgentStatus::Running,
                mode: None,
                resumed_from: None,
                source: Source::Terminal,
                provider_session_id: Some(session_id.to_string()),
                model: None,
                started_at: 0,
                ended_at: None,
                exit_code: None,
                result: None,
                error: None,
                usage: Usage::default(),
                nodes: vec![root],
                tool_calls: vec![],
                messages: vec![],
                ext: RunExt::default(),
            },
            files: HashMap::new(),
            open: HashMap::new(),
            agent_calls: HashMap::new(),
            usage: Usage::default(),
            api_error: None,
            junk: false,
            seq: 0,
            dirty: false,
        }
    }

    fn node_mut(&mut self, id: &str) -> Option<&mut AgentNode> {
        self.s.nodes.iter_mut().find(|n| n.id == id)
    }

    fn set_activity(&mut self, node: &str, activity: Option<String>) {
        if let Some(n) = self.node_mut(node) {
            n.activity = activity;
        }
    }

    fn message(&mut self, node: &str, kind: MessageKind, text: &str, at: i64) {
        self.seq += 1;
        self.s.messages.push(AgentMessage { id: format!("m{}", self.seq), node_id: node.to_string(), kind, text: capped(text, MAX_TEXT), at });
        if self.s.messages.len() > MAX_MESSAGES {
            let drop = self.s.messages.len() - MAX_MESSAGES;
            self.s.messages.drain(0..drop);
        }
    }

    /// Read whatever complete lines `path` has gained since the last call.
    fn advance(&mut self, path: &Path, node: &str, main: bool) -> std::io::Result<()> {
        let len = std::fs::metadata(path)?.len();
        let mut cur = self.files.remove(path).unwrap_or_else(|| Cursor::new(node));
        let read = if len > cur.offset && !self.junk { self.read_from(path, &mut cur, main) } else { Ok(()) };
        self.files.insert(path.to_path_buf(), cur);
        read
    }

    fn read_from(&mut self, path: &Path, cur: &mut Cursor, main: bool) -> std::io::Result<()> {
        let mut f = File::open(path)?;
        f.seek(SeekFrom::Start(cur.offset))?;
        let mut r = BufReader::with_capacity(1 << 16, f);
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = r.read_until(b'\n', &mut line)?;
            // A line still being written has no newline yet: leave it for
            // the next pass rather than parse half a record.
            if n == 0 || line.last() != Some(&b'\n') {
                return Ok(());
            }
            cur.offset += n as u64;
            if !relevant(&line) {
                continue;
            }
            if let Ok(rec) = serde_json::from_slice::<Value>(&line) {
                self.record(&rec, cur, main);
                if self.junk {
                    return Ok(());
                }
            }
        }
    }

    fn record(&mut self, rec: &Value, cur: &mut Cursor, main: bool) {
        let kind = st(rec, "type");
        if !matches!(kind, Some("user" | "assistant")) {
            return;
        }
        // Older Claude Code inlined subagent turns in the main file with
        // nothing tying them to the call that spawned them.
        if main && flag(rec, "isSidechain") {
            return;
        }
        let Some(msg) = rec.get("message") else { return };
        let at = st(rec, "timestamp").and_then(parse_ts).unwrap_or(cur.last_at);
        cur.last_at = cur.last_at.max(at);
        if self.s.cwd.is_empty() {
            if let Some(c) = st(rec, "cwd") {
                self.s.cwd = c.to_string();
            }
        }
        if main && self.s.started_at == 0 {
            self.s.started_at = at;
        }
        if let Some(n) = self.node_mut(&cur.node) {
            if n.started_at == 0 {
                n.started_at = at;
            }
        }
        if kind == Some("user") {
            self.user(rec, msg, cur, main, at);
        } else {
            self.assistant(rec, msg, cur, main, at);
        }
        self.dirty = true;
    }

    fn user(&mut self, rec: &Value, msg: &Value, cur: &mut Cursor, main: bool, at: i64) {
        if flag(rec, "isMeta") || flag(rec, "isCompactSummary") {
            return;
        }
        let mut said: Vec<&str> = Vec::new();
        match msg.get("content") {
            Some(Value::String(t)) => said.push(t),
            Some(Value::Array(blocks)) => {
                for b in blocks {
                    match st(b, "type") {
                        Some("text") => said.extend(st(b, "text")),
                        Some("tool_result") => self.tool_result(rec, b, cur, at),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        // What the person typed. The harness's own blocks (reminders, slash
        // command echoes, hook output) all open with a tag.
        let text = said.iter().map(|t| t.trim()).filter(|t| !t.is_empty() && !t.starts_with('<')).collect::<Vec<_>>().join("\n");
        if text.is_empty() {
            return;
        }
        if text.starts_with(INTERRUPTED) {
            cur.mid_turn = false;
            self.set_activity(&cur.node, None);
            return;
        }
        cur.mid_turn = true;
        // A subagent's "user" is its parent's task, already on the node.
        if !main || text.starts_with(CONTINUED) {
            return;
        }
        if self.s.prompt.is_empty() {
            if text.starts_with(SUMMARIZER_PROMPT) {
                self.junk = true;
                return;
            }
            self.s.prompt = capped(&text, MAX_PROMPT);
        }
        self.message(ROOT, MessageKind::User, &text, at);
    }

    fn tool_result(&mut self, rec: &Value, block: &Value, cur: &mut Cursor, at: i64) {
        let Some(id) = st(block, "tool_use_id") else { return };
        let is_error = flag(block, "is_error");
        let mut head = String::new();
        match block.get("content") {
            Some(Value::String(s)) => head.extend(s.chars().take(RESULT_HEAD)),
            Some(Value::Array(a)) => {
                for t in a.iter().filter_map(|x| st(x, "text")) {
                    let room = RESULT_HEAD.saturating_sub(head.len());
                    if room == 0 {
                        break;
                    }
                    if !head.is_empty() {
                        head.push(' ');
                    }
                    head.extend(t.chars().take(room));
                }
            }
            _ => {}
        }
        if let Some(c) = self.s.tool_calls.iter_mut().rev().find(|c| c.id == id) {
            c.status = if is_error { ToolStatus::Error } else { ToolStatus::Ok };
            c.result = Some(preview(&head));
            c.ended_at = Some(at);
        }
        cur.mid_turn = true;
        let Some((owner, delegated)) = self.open.remove(id) else { return };
        self.set_activity(&owner, None);
        if !delegated {
            return;
        }
        let meta = rec.get("toolUseResult");
        if let Some(agent) = meta.and_then(|m| st(m, "agentId")) {
            self.agent_calls.insert(agent.to_string(), id.to_string());
        }
        // A background agent's "result" is only the launch receipt; its own
        // transcript says when it actually finishes.
        let background = meta.map(|m| flag(m, "isAsync") || st(m, "status") == Some("async_launched")).unwrap_or(false);
        if !background {
            if let Some(n) = self.node_mut(id) {
                n.status = if is_error { NodeStatus::Failed } else { NodeStatus::Done };
                n.ended_at = Some(at);
                n.activity = None;
            }
        }
    }

    fn assistant(&mut self, rec: &Value, msg: &Value, cur: &mut Cursor, main: bool, at: i64) {
        let blocks = msg.get("content").and_then(|c| c.as_array());
        // Claude Code records its own failures (an expired login, an API
        // error) as an assistant turn rather than as an error event.
        if flag(rec, "isApiErrorMessage") || rec.get("error").map(|e| !e.is_null()).unwrap_or(false) {
            let text = blocks.into_iter().flatten().filter_map(|b| st(b, "text")).collect::<Vec<_>>().join(" ");
            if !text.trim().is_empty() {
                self.message(&cur.node, MessageKind::Text, &text, at);
                if main {
                    self.api_error = Some(capped(text.trim(), 600));
                }
            }
            cur.mid_turn = false;
            self.set_activity(&cur.node, None);
            return;
        }
        if main {
            self.api_error = None;
            if let Some(m) = st(msg, "model").filter(|m| !m.starts_with('<')) {
                if self.s.model.as_deref() != Some(m) {
                    self.s.model = Some(m.to_string());
                }
            }
        }
        if let (Some(id), Some(u)) = (st(msg, "id"), msg.get("usage")) {
            let usage = Usage {
                input_tokens: num(u, "input_tokens"),
                output_tokens: num(u, "output_tokens"),
                cache_read_tokens: num(u, "cache_read_input_tokens"),
                cache_creation_tokens: num(u, "cache_creation_input_tokens"),
                cost_usd: None,
                by_model: vec![],
            };
            if cur.pending.as_ref().map(|(p, _)| p != id).unwrap_or(false) {
                if let Some((_, done)) = cur.pending.take() {
                    add(&mut self.usage, &done);
                }
            }
            cur.pending = Some((id.to_string(), usage));
        }

        let cwd = self.s.cwd.clone();
        for block in blocks.into_iter().flatten() {
            match st(block, "type") {
                Some("text") => {
                    if let Some(t) = st(block, "text").filter(|t| !t.trim().is_empty()) {
                        self.message(&cur.node, MessageKind::Text, t, at);
                    }
                }
                Some("thinking") => {
                    if let Some(t) = st(block, "thinking").filter(|t| !t.trim().is_empty()) {
                        self.message(&cur.node, MessageKind::Thinking, t, at);
                    }
                }
                Some("tool_use") => {
                    let Some(id) = st(block, "id") else { continue };
                    let name = st(block, "name").unwrap_or("tool");
                    let input = block.get("input").cloned().unwrap_or(Value::Null);
                    let mut call = new_call(id, &cur.node, name, &input, &cwd);
                    call.started_at = at;
                    let delegated = call.effect == ToolEffect::Delegate;
                    let activity = activity_for(&call.name, &call.summary);
                    if let Some(n) = self.node_mut(&cur.node) {
                        n.tool_calls += 1;
                        n.activity = Some(activity);
                        if let Some(p) = &call.path {
                            if !n.files.contains(p) {
                                n.files.push(p.clone());
                            }
                        }
                    }
                    self.open.insert(id.to_string(), (cur.node.clone(), delegated));
                    self.s.tool_calls.push(call);
                    if delegated {
                        self.delegate(id, &cur.node, &input, at);
                    }
                }
                _ => {}
            }
        }
        match st(msg, "stop_reason") {
            Some("end_turn" | "stop_sequence" | "max_tokens" | "refusal") => {
                cur.mid_turn = false;
                self.set_activity(&cur.node, None);
            }
            _ => cur.mid_turn = true,
        }
    }

    /// A delegation creates the subagent's node, keyed by the tool call id —
    /// the same convention the stream adapter uses.
    fn delegate(&mut self, id: &str, parent: &str, input: &Value, at: i64) {
        let name = st(input, "subagent_type").unwrap_or("subagent").to_string();
        let task = st(input, "description").map(String::from).or_else(|| {
            let f = first_line(st(input, "prompt").unwrap_or(""), 200);
            (!f.is_empty()).then_some(f)
        });
        match self.node_mut(id) {
            // Its transcript was read before the call that spawned it.
            Some(n) => {
                n.parent_id = Some(parent.to_string());
                n.name = name;
                n.task = task.or(n.task.take());
                n.started_at = if n.started_at == 0 { at } else { n.started_at.min(at) };
            }
            None => self.s.nodes.push(AgentNode {
                id: id.to_string(),
                parent_id: Some(parent.to_string()),
                name,
                kind: NodeKind::Subagent,
                status: NodeStatus::Running,
                task,
                started_at: at,
                ended_at: None,
                activity: None,
                tool_calls: 0,
                files: vec![],
                model: None,
            }),
        }
    }

    /// Which node a subagent transcript belongs to. Its `.meta.json` names
    /// the spawning tool call; failing that, the call's result did. `None`
    /// until one of them is known.
    fn agent_node(&mut self, path: &Path, agent_id: &str) -> Option<String> {
        let meta: Value = std::fs::read_to_string(path.with_extension("meta.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
        let tool = st(&meta, "toolUseId").map(String::from).or_else(|| self.agent_calls.get(agent_id).cloned())?;
        if self.node_mut(&tool).is_none() {
            self.s.nodes.push(AgentNode {
                id: tool.clone(),
                parent_id: Some(ROOT.to_string()),
                name: st(&meta, "agentType").unwrap_or("subagent").to_string(),
                kind: NodeKind::Subagent,
                status: NodeStatus::Running,
                task: st(&meta, "description").map(String::from),
                started_at: 0,
                ended_at: None,
                activity: None,
                tool_calls: 0,
                files: vec![],
                model: None,
            });
        }
        Some(tool)
    }

    fn mid_turn(&self) -> bool {
        self.files.values().any(|c| c.mid_turn)
    }

    fn worth_showing(&self) -> bool {
        !self.junk && self.s.started_at != 0 && (!self.s.prompt.is_empty() || !self.s.tool_calls.is_empty())
    }

    /// The session as it should be shown right now. Liveness is a fact about
    /// the clock, not the transcript, so it is applied to a copy.
    fn snapshot(&self, live: bool, project: String) -> AgentSession {
        let mut s = self.s.clone();
        s.project = project;
        if s.prompt.is_empty() {
            s.prompt = "(no typed prompt)".into();
        }
        s.usage = self.usage.clone();
        for c in self.files.values() {
            if let Some((_, u)) = &c.pending {
                add(&mut s.usage, u);
            }
        }
        let end = self.files.values().map(|c| c.last_at).max().unwrap_or(0).max(s.started_at);
        // A subagent is done when its own transcript has finished its turn.
        for c in self.files.values().filter(|c| c.node != ROOT && (!c.mid_turn || !live)) {
            if let Some(n) = s.nodes.iter_mut().find(|n| n.id == c.node && n.status == NodeStatus::Running) {
                n.status = NodeStatus::Done;
                n.ended_at = Some(c.last_at);
                n.activity = None;
            }
        }
        if live {
            s.status = AgentStatus::Running;
            return s;
        }
        s.status = if self.api_error.is_some() { AgentStatus::Failed } else { AgentStatus::Succeeded };
        s.error = self.api_error.clone();
        s.ended_at = Some(end);
        if s.error.is_none() {
            s.result = s.messages.iter().rev().find(|m| m.node_id == ROOT && m.kind == MessageKind::Text).map(|m| m.text.clone());
        }
        for n in s.nodes.iter_mut() {
            n.activity = None;
            if n.status == NodeStatus::Running {
                n.status = NodeStatus::Done;
                n.ended_at = Some(end);
            }
        }
        for c in s.tool_calls.iter_mut().filter(|c| c.status == ToolStatus::Running) {
            c.status = ToolStatus::Error;
            c.result = Some("No result recorded — the session ended first.".into());
        }
        s
    }
}

/* ── Project roots ─────────────────────────────────────────────────────── */

type Roots = (u64, Vec<(String, String)>);

fn roots() -> &'static RwLock<Roots> {
    static R: OnceLock<RwLock<Roots>> = OnceLock::new();
    R.get_or_init(|| RwLock::new((1, Vec::new())))
}

/// Tell the importer which folders are DevDeck projects, as (name, path), so
/// a session is filed under the project that owns its working directory.
pub fn set_roots(projects: Vec<(String, String)>) {
    if roots().read().unwrap().1 == projects {
        return;
    }
    let mut r = roots().write().unwrap();
    r.0 += 1;
    r.1 = projects;
}

fn project_for(roots: &[(String, String)], cwd: &str) -> String {
    roots
        .iter()
        .filter(|(_, path)| {
            let p = path.trim_end_matches('/');
            cwd == p || cwd.starts_with(&format!("{p}/"))
        })
        .max_by_key(|(_, path)| path.len())
        .map(|(name, _)| name.clone())
        .unwrap_or_else(|| if cwd.is_empty() { "unknown".into() } else { basename(cwd) })
}

/* ── Scanning and the published view ───────────────────────────────────── */

struct Entry {
    id: String,
    b: Builder,
    live: bool,
    roots_ver: u64,
    /// What Noon reported when this was last published.
    noon_ver: u64,
    version: u64,
}

impl Entry {
    fn new(session_id: &str) -> Self {
        Self { id: format!("{ID_PREFIX}{session_id}"), b: Builder::new(session_id), live: false, roots_ver: 0, noon_ver: 0, version: 0 }
    }
}

struct View {
    version: u64,
    session: Arc<AgentSession>,
    summary: SessionSummary,
}

fn scan_state() -> &'static Mutex<HashMap<PathBuf, Entry>> {
    static S: OnceLock<Mutex<HashMap<PathBuf, Entry>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashMap::new()))
}

fn view() -> &'static RwLock<HashMap<String, View>> {
    static V: OnceLock<RwLock<HashMap<String, View>>> = OnceLock::new();
    V.get_or_init(|| RwLock::new(HashMap::new()))
}

static LIVE: AtomicUsize = AtomicUsize::new(0);

fn transcripts_dir() -> PathBuf {
    std::env::var("DEVDECK_CLAUDE_PROJECTS").map(PathBuf::from).unwrap_or_else(|_| home().join(".claude/projects"))
}

fn mtime_ms(m: &std::fs::Metadata) -> i64 {
    m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Every session transcript modified recently enough to matter, newest first.
fn list_transcripts(dir: &Path) -> Vec<(i64, u64, PathBuf)> {
    let cutoff = SystemTime::now().checked_sub(MAX_AGE).and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64).unwrap_or(0);
    let mut out = Vec::new();
    for project in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        for f in std::fs::read_dir(project.path()).into_iter().flatten().flatten() {
            let path = f.path();
            if path.extension().map(|x| x != "jsonl").unwrap_or(true) {
                continue;
            }
            let Ok(meta) = f.metadata() else { continue };
            let m = mtime_ms(&meta);
            if m >= cutoff {
                out.push((m, meta.len(), path));
            }
        }
    }
    out.sort_by(|a, b| b.0.cmp(&a.0));
    out
}

/// `<session>/subagents/agent-<id>.jsonl` beside a session transcript.
fn list_agents(transcript: &Path) -> Vec<(i64, PathBuf, String)> {
    let dir = transcript.with_extension("").join("subagents");
    let mut out = Vec::new();
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = f.path();
        if path.extension().map(|x| x != "jsonl").unwrap_or(true) {
            continue;
        }
        let Some(agent) = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.strip_prefix("agent-")).map(String::from) else { continue };
        let m = f.metadata().map(|m| mtime_ms(&m)).unwrap_or(0);
        out.push((m, path, agent));
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}

/// Bring the published view up to date with the transcripts on disk. Blocking
/// (the first pass reads everything); call it off the UI thread.
pub fn refresh() {
    let mut scan = scan_state().lock().unwrap();
    let now = now_ms();
    // A run DevDeck launched also leaves a transcript; it is already listed.
    let launched = super::manager::agents().launched_ids();
    let (roots_ver, roots) = roots().read().unwrap().clone();
    let noon_ver = super::noon::version();
    let mut kept: HashSet<PathBuf> = HashSet::new();
    let mut shown: HashSet<String> = HashSet::new();
    let mut live_n = 0;
    let mut changed = false;

    for (mtime, len, path) in list_transcripts(&transcripts_dir()) {
        if shown.len() >= MAX_SESSIONS {
            break;
        }
        let Some(sid) = path.file_stem().and_then(|s| s.to_str()).map(String::from) else { continue };
        if launched.contains(&sid) {
            continue;
        }
        let e = scan.entry(path.clone()).or_insert_with(|| Entry::new(&sid));
        // Truncated or replaced underneath us: start over.
        if e.b.files.get(&path).map(|c| len < c.offset).unwrap_or(false) {
            *e = Entry::new(&sid);
        }
        kept.insert(path.clone());
        let _ = e.b.advance(&path, ROOT, true);
        if e.b.junk {
            continue;
        }
        let mut latest = mtime;
        for (amtime, apath, agent) in list_agents(&path) {
            latest = latest.max(amtime);
            let node = match e.b.files.get(&apath) {
                Some(c) => c.node.clone(),
                None => match e.b.agent_node(&apath, &agent) {
                    Some(n) => n,
                    None => continue,
                },
            };
            let _ = e.b.advance(&apath, &node, false);
        }
        if !e.b.worth_showing() {
            continue;
        }
        shown.insert(e.id.clone());
        // A session in a Noon task's workspace is that task. Noon knows
        // whether the agent is running; a transcript can only guess from how
        // recently it grew.
        let noon = super::noon::for_workspace(&e.b.s.cwd);
        let live = match &noon {
            Some((n, _)) if !n.live => false,
            Some((n, _)) if n.needs.is_none() => true,
            _ => e.b.mid_turn() && now - latest < LIVE_WINDOW_MS,
        };
        if live {
            live_n += 1;
        }
        if e.b.dirty || live != e.live || e.roots_ver != roots_ver || e.noon_ver != noon_ver || e.version == 0 {
            e.b.dirty = false;
            e.live = live;
            e.roots_ver = roots_ver;
            e.noon_ver = noon_ver;
            e.version += 1;
            // Filed under the repository the task belongs to, not its workspace.
            let home = noon.as_ref().and_then(|(_, path)| path.clone()).unwrap_or_else(|| e.b.s.cwd.clone());
            let mut session = e.b.snapshot(live, project_for(&roots, &home));
            session.ext.noon = noon.map(|(n, _)| n);
            let summary = SessionSummary::of(&session);
            view().write().unwrap().insert(e.id.clone(), View { version: e.version, session: Arc::new(session), summary });
            changed = true;
        }
    }

    scan.retain(|p, _| kept.contains(p));
    {
        let mut v = view().write().unwrap();
        let before = v.len();
        v.retain(|id, _| shown.contains(id));
        changed |= v.len() != before;
    }
    LIVE.store(live_n, Ordering::Relaxed);
    if changed {
        crate::bg::repaint();
    }
}

/// Refresh on a background thread unless one is already running.
pub fn refresh_async() {
    static BUSY: AtomicBool = AtomicBool::new(false);
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    crate::bg::spawn(|| {
        refresh();
        BUSY.store(false, Ordering::SeqCst);
    });
}

pub fn is_terminal(id: &str) -> bool {
    id.starts_with(ID_PREFIX)
}

pub fn version(id: &str) -> Option<u64> {
    view().read().unwrap().get(id).map(|v| v.version)
}

pub fn snapshot(id: &str) -> Option<(u64, AgentSession)> {
    view().read().unwrap().get(id).map(|v| (v.version, (*v.session).clone()))
}

/// A session by id, reading transcripts first if it has not been seen yet.
pub fn get(id: &str) -> Option<AgentSession> {
    if let Some((_, s)) = snapshot(id) {
        return Some(s);
    }
    refresh();
    snapshot(id).map(|(_, s)| s)
}

/// Working folders of the sessions shown, so a Noon task with a transcript
/// is not listed twice.
pub fn cwds() -> HashSet<String> {
    view().read().unwrap().values().map(|v| v.session.cwd.clone()).collect()
}

/// The DevDeck project a folder belongs to.
pub fn project_of(path: &str) -> String {
    project_for(&roots().read().unwrap().1, path)
}

pub fn summaries() -> Vec<SessionSummary> {
    view().read().unwrap().values().map(|v| v.summary.clone()).collect()
}

/// The most recently started sessions in full, for the activity graph.
pub fn recent(limit: usize) -> Vec<AgentSession> {
    let v = view().read().unwrap();
    let mut all: Vec<&Arc<AgentSession>> = v.values().map(|x| &x.session).collect();
    all.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    all.into_iter().take(limit).map(|s| (**s).clone()).collect()
}

/// Terminal sessions mid-turn as of the last refresh.
pub fn live_count() -> usize {
    LIVE.load(Ordering::Relaxed)
}

/// How often the app looks for new transcript bytes.
pub const POLL: Duration = Duration::from_secs(3);

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: &[&str] = &[
        r#"{"type":"api-request-blob","message":{"role":"user","content":[{"type":"text","text":"noise"}]}}"#,
        r#"{"type":"user","isMeta":true,"timestamp":"2026-11-13T03:00:00.000Z","cwd":"/proj","message":{"role":"user","content":"Caveat: local command output"}}"#,
        r#"{"type":"user","timestamp":"2026-11-13T03:00:01.000Z","cwd":"/proj","message":{"role":"user","content":[{"type":"text","text":"<system-reminder>ignore me</system-reminder>"},{"type":"text","text":"fix the scanner"}]}}"#,
        r#"{"type":"assistant","timestamp":"2026-11-13T03:00:02.000Z","cwd":"/proj","message":{"id":"msg_1","model":"claude-opus-5-5","stop_reason":null,"usage":{"input_tokens":10,"output_tokens":1,"cache_read_input_tokens":100},"content":[{"type":"thinking","thinking":"hmm"}]}}"#,
        r#"{"type":"assistant","timestamp":"2026-11-13T03:00:03.000Z","cwd":"/proj","message":{"id":"msg_1","model":"claude-opus-5-5","stop_reason":"tool_use","usage":{"input_tokens":10,"output_tokens":7,"cache_read_input_tokens":100},"content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"src/scan.rs"}}]}}"#,
        r#"{"type":"user","timestamp":"2026-11-13T03:00:04.000Z","cwd":"/proj","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"fn scan() {}"}]}}"#,
        r#"{"type":"assistant","timestamp":"2026-11-13T03:00:05.000Z","cwd":"/proj","message":{"id":"msg_2","model":"claude-opus-5-5","stop_reason":"tool_use","usage":{"input_tokens":20,"output_tokens":5},"content":[{"type":"tool_use","id":"t2","name":"Agent","input":{"subagent_type":"Explore","description":"find callers","prompt":"look"}}]}}"#,
        r#"{"type":"user","timestamp":"2026-11-13T03:00:09.000Z","cwd":"/proj","toolUseResult":{"status":"completed","agentId":"a1"},"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","content":[{"type":"text","text":"two callers"}]}]}}"#,
        r#"{"type":"assistant","timestamp":"2026-11-13T03:00:10.000Z","cwd":"/proj","message":{"id":"msg_3","model":"claude-opus-5-5","stop_reason":"end_turn","usage":{"input_tokens":30,"output_tokens":9},"content":[{"type":"text","text":"Fixed it."}]}}"#,
    ];

    const AGENT: &[&str] = &[
        r#"{"type":"user","isSidechain":true,"agentId":"a1","timestamp":"2026-11-13T03:00:06.000Z","cwd":"/proj","message":{"role":"user","content":"look"}}"#,
        r#"{"type":"assistant","isSidechain":true,"timestamp":"2026-11-13T03:00:07.000Z","cwd":"/proj","message":{"id":"msg_a","stop_reason":"tool_use","usage":{"input_tokens":4,"output_tokens":2},"content":[{"type":"tool_use","id":"t3","name":"Edit","input":{"file_path":"/proj/src/git.rs"}}]}}"#,
        r#"{"type":"user","isSidechain":true,"timestamp":"2026-11-13T03:00:08.000Z","cwd":"/proj","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t3","content":"ok"}]}}"#,
        r#"{"type":"assistant","isSidechain":true,"timestamp":"2026-11-13T03:00:08.500Z","cwd":"/proj","message":{"id":"msg_b","stop_reason":"end_turn","usage":{"input_tokens":5,"output_tokens":3},"content":[{"type":"text","text":"two callers"}]}}"#,
    ];

    fn feed(b: &mut Builder, cur: &mut Cursor, lines: &[&str], main: bool) {
        for l in lines {
            if relevant(l.as_bytes()) {
                b.record(&serde_json::from_str(l).unwrap(), cur, main);
            }
        }
    }

    fn built() -> Builder {
        let mut b = Builder::new("sid");
        let mut main = Cursor::new(ROOT);
        feed(&mut b, &mut main, &MAIN[..7], true);
        // The subagent runs between the delegation and its result.
        let mut agent = Cursor::new("t2");
        feed(&mut b, &mut agent, AGENT, false);
        feed(&mut b, &mut main, &MAIN[7..], true);
        b.files.insert("main".into(), main);
        b.files.insert("agent".into(), agent);
        b
    }

    #[test]
    fn reads_a_session_with_a_subagent() {
        let b = built();
        let s = b.snapshot(false, "proj".into());
        assert_eq!(s.id, "term-sid");
        assert_eq!(s.source, Source::Terminal);
        assert_eq!(s.prompt, "fix the scanner");
        assert_eq!(s.cwd, "/proj");
        assert_eq!(s.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(s.status, AgentStatus::Succeeded);
        assert_eq!(s.result.as_deref(), Some("Fixed it."));
        assert_eq!(s.started_at, parse_ts("2026-11-13T03:00:00.000Z").unwrap());
        assert_eq!(s.ended_at, parse_ts("2026-11-13T03:00:10.000Z"));

        // msg_1 is written twice with a running total; only its last counts.
        assert_eq!(s.usage.input_tokens, 10 + 20 + 30 + 4 + 5);
        assert_eq!(s.usage.output_tokens, 7 + 5 + 9 + 2 + 3);
        assert_eq!(s.usage.cache_read_tokens, 100);

        assert_eq!(s.tool_calls.len(), 3);
        assert!(s.tool_calls.iter().all(|c| c.status == ToolStatus::Ok));
        let read = s.tool_calls.iter().find(|c| c.id == "t1").unwrap();
        assert_eq!(read.path.as_deref(), Some("/proj/src/scan.rs"));
        assert_eq!(read.started_at, parse_ts("2026-11-13T03:00:03.000Z").unwrap());

        let sub = s.nodes.iter().find(|n| n.id == "t2").unwrap();
        assert_eq!((sub.name.as_str(), sub.status), ("Explore", NodeStatus::Done));
        assert_eq!(sub.parent_id.as_deref(), Some(ROOT));
        assert_eq!(sub.files, vec!["/proj/src/git.rs"]);
        assert_eq!(s.tool_calls.iter().find(|c| c.id == "t3").unwrap().node_id, "t2");

        let kinds: Vec<MessageKind> = s.messages.iter().filter(|m| m.node_id == ROOT).map(|m| m.kind).collect();
        assert_eq!(kinds, vec![MessageKind::User, MessageKind::Thinking, MessageKind::Text]);
    }

    #[test]
    fn mid_turn_session_is_live_only_while_fresh() {
        let mut b = Builder::new("sid");
        let mut main = Cursor::new(ROOT);
        feed(&mut b, &mut main, &MAIN[..5], true);
        b.files.insert("main".into(), main);
        assert!(b.mid_turn());
        let live = b.snapshot(true, "p".into());
        assert_eq!(live.status, AgentStatus::Running);
        assert_eq!(live.nodes[0].activity.as_deref(), Some("Reading src/scan.rs"));
        // Same transcript, gone quiet: the open call is closed out.
        let stale = b.snapshot(false, "p".into());
        assert_eq!(stale.status, AgentStatus::Succeeded);
        assert_eq!(stale.tool_calls[0].status, ToolStatus::Error);
        assert!(stale.nodes[0].activity.is_none());
    }

    #[test]
    fn summarizer_runs_are_not_sessions() {
        let mut b = Builder::new("sid");
        let mut cur = Cursor::new(ROOT);
        feed(&mut b, &mut cur, &[r#"{"type":"user","timestamp":"2026-11-13T03:00:01.000Z","cwd":"/proj","message":{"role":"user","content":"=== BEGIN MANIFEST ===\nRepository: x"}}"#], true);
        assert!(b.junk);
        assert!(!b.worth_showing());
    }

    #[test]
    fn an_expired_login_fails_the_session() {
        let mut b = Builder::new("sid");
        let mut cur = Cursor::new(ROOT);
        feed(
            &mut b,
            &mut cur,
            &[
                MAIN[2],
                r#"{"type":"assistant","isApiErrorMessage":true,"error":"authentication_failed","timestamp":"2026-11-13T03:00:02.000Z","message":{"id":"x","model":"<synthetic>","stop_reason":"stop_sequence","content":[{"type":"text","text":"Failed to authenticate: OAuth session expired"}]}}"#,
            ],
            true,
        );
        b.files.insert("main".into(), cur);
        assert!(!b.mid_turn());
        let s = b.snapshot(false, "p".into());
        assert_eq!(s.status, AgentStatus::Failed);
        assert_eq!(s.error.as_deref(), Some("Failed to authenticate: OAuth session expired"));
        assert!(s.model.is_none());
    }

    #[test]
    fn reads_only_new_complete_lines() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("devdeck-transcripts-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sid.jsonl");
        let (whole, partial) = MAIN[4].split_at(40);
        let mut f = File::create(&path).unwrap();
        write!(f, "{}\n{}\n{}\n{}", MAIN[0], MAIN[2], MAIN[3], whole).unwrap();
        f.flush().unwrap();

        let mut b = Builder::new("sid");
        b.advance(&path, ROOT, true).unwrap();
        assert_eq!(b.s.prompt, "fix the scanner");
        assert!(b.s.tool_calls.is_empty(), "half-written record must wait");
        let offset = b.files[&path].offset;

        writeln!(f, "{partial}").unwrap();
        writeln!(f, "{}", MAIN[5]).unwrap();
        f.flush().unwrap();
        b.advance(&path, ROOT, true).unwrap();
        assert!(b.files[&path].offset > offset);
        assert_eq!(b.s.tool_calls.len(), 1);
        assert_eq!(b.s.tool_calls[0].status, ToolStatus::Ok);
        assert_eq!(b.s.messages.iter().filter(|m| m.kind == MessageKind::User).count(), 1, "nothing is read twice");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn files_a_session_under_the_project_that_owns_its_cwd() {
        let roots = vec![("dev".to_string(), "/u/dev".to_string()), ("galleries".to_string(), "/u/dev/galleries".to_string())];
        assert_eq!(project_for(&roots, "/u/dev/galleries/site"), "galleries");
        assert_eq!(project_for(&roots, "/u/dev/galleries"), "galleries");
        assert_eq!(project_for(&roots, "/u/dev/galleries-site"), "dev");
        assert_eq!(project_for(&roots, "/u/Downloads/scratch"), "scratch");
    }

    /// Set DEVDECK_TEST_TRANSCRIPTS=1 to read this machine's real transcripts
    /// and report what the importer makes of them.
    #[test]
    fn real_transcripts() {
        if std::env::var("DEVDECK_TEST_TRANSCRIPTS").is_err() {
            return;
        }
        let t = std::time::Instant::now();
        refresh();
        let first = t.elapsed();
        let t = std::time::Instant::now();
        refresh();
        let again = t.elapsed();
        let mut all = summaries();
        all.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        eprintln!("{} sessions · {} live · first pass {first:?} · second pass {again:?}", all.len(), live_count());
        for s in all.iter().take(12) {
            eprintln!("  {:<22} {:<9} {:>4} tools {:>2} sub  {}", s.project, s.status.label(), s.tool_calls, s.subagents, crate::util::truncate(&s.prompt, 60));
        }
        assert!(all.iter().all(|s| !s.prompt.starts_with(SUMMARIZER_PROMPT)));

        // The same data as the Runs list sees it: filed under real projects,
        // merged with DevDeck's own runs, nothing listed twice.
        let projects = crate::scan::scan_projects();
        set_roots(projects.iter().map(|p| (p.name.clone(), p.path.clone())).collect());
        refresh();
        let history = super::super::manager::agents().history(None);
        let terminal = history.iter().filter(|s| s.source == Source::Terminal).count();
        let mut by_project: std::collections::BTreeMap<&str, usize> = Default::default();
        for s in history.iter().filter(|s| s.source == Source::Terminal) {
            *by_project.entry(s.project.as_str()).or_default() += 1;
        }
        eprintln!("Runs list: {} total · {terminal} terminal · {} launched here", history.len(), history.len() - terminal);
        eprintln!("terminal sessions by project: {by_project:?}");
        let unknown: Vec<&&str> = by_project.keys().filter(|k| !projects.iter().any(|p| p.name == **k)).collect();
        eprintln!("not in a DevDeck project: {unknown:?}");
        let mut ids: Vec<&str> = history.iter().map(|s| s.id.as_str()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), history.len(), "a run is listed twice");
        let launched = super::super::manager::agents().launched_ids();
        assert!(history.iter().filter(|s| s.source == Source::Terminal).all(|s| !launched.contains(s.id.trim_start_matches(ID_PREFIX))));
        let graph = super::super::graph::build(&super::super::manager::agents().all_for_graph(), &projects.iter().map(|p| (p.name.clone(), p.path.clone())).collect::<Vec<_>>());
        eprintln!("graph: {} runs · {} files · {} cross-project links", graph.sessions, graph.files, graph.cross_project_links);
    }
}
