//! Observability for the agent-log pipeline (the shared-memory system every
//! agent on this machine writes through):
//!
//!   Stop hook → spool (~/.agent-log/spool) → drainer → Postgres
//!                                            clawd workers ← tasks table
//!
//! Every probe is independent and failure-isolated: a dead database must
//! still yield spool and clawd readings. This module only ever reads, except
//! for launching the drainer on demand.

use postgres::{Client, SimpleQueryMessage, SimpleQueryRow};
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::util::{home, now_ms};

/* ── Config ────────────────────────────────────────────────────────────── */

/// Where agent-log-db's scripts live: DEVDECK_AGENTLOG_DIR, then the copy
/// inside a release bundle, then the `~/dev` checkout.
pub fn repo_dir() -> PathBuf {
    if let Ok(p) = std::env::var("DEVDECK_AGENTLOG_DIR") {
        return PathBuf::from(p);
    }
    if let Some(r) = crate::config::bundle_resources() {
        let d = r.join("agentlog");
        if d.is_dir() {
            return d;
        }
    }
    checkout_dir()
}

/// The development checkout of agent-log-db.
pub fn checkout_dir() -> PathBuf {
    home().join("dev/agent-log-db")
}

/// The env file the pipeline's Node processes load: `~/.devdeck/agentlog.env`
/// when it exists, else the checkout's `.env` (the pre-bundle setup).
pub fn env_file() -> Option<PathBuf> {
    [crate::config::agentlog_env_file(), checkout_dir().join(".env"), repo_dir().join(".env")]
        .into_iter()
        .find(|p| p.is_file())
}

/// KEY=VALUE pairs from `env_file()`, for handing to child processes.
pub fn env_vars() -> HashMap<String, String> {
    env_file()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|t| parse_env(&t))
        .unwrap_or_default()
}

fn agent_log_home() -> PathBuf {
    std::env::var("AGENT_LOG_HOME").map(PathBuf::from).unwrap_or_else(|_| home().join(".agent-log"))
}

fn spool_dir() -> PathBuf {
    agent_log_home().join("spool")
}

pub fn clawd_url() -> String {
    std::env::var("DEVDECK_CLAWD_URL").unwrap_or_else(|_| "http://127.0.0.1:8787".into())
}

pub fn explorer_url() -> String {
    std::env::var("DEVDECK_AGENTLOG_UI_URL").unwrap_or_else(|_| "http://localhost:3030".into())
}

/// Minimal KEY=VALUE parser — agent-log-db's .env never quotes or interpolates.
fn parse_env(text: &str) -> HashMap<String, String> {
    let re = regex::Regex::new(r"^\s*([A-Z0-9_]+)\s*=\s*(.*?)\s*$").unwrap();
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| re.captures(l).map(|c| (c[1].to_string(), c[2].to_string())))
        .collect()
}

pub fn database_url() -> Option<String> {
    if let Ok(u) = std::env::var("DEVDECK_AGENTLOG_DB_URL") {
        return Some(u);
    }
    let env = env_vars();
    ["DATABASE_URL_AGENT_READER", "DATABASE_URL_AGENT_WRITER", "DATABASE_URL_OWNER"]
        .iter()
        .find_map(|k| env.get(*k).filter(|v| !v.is_empty()).cloned())
}

/* ── Database ──────────────────────────────────────────────────────────── */

static CLIENT: Mutex<Option<(String, Client)>> = Mutex::new(None);

fn connect(url: &str) -> Result<Client, String> {
    let mut cfg: postgres::Config = url.parse().map_err(|e: postgres::Error| e.to_string())?;
    cfg.connect_timeout(Duration::from_secs(5));
    let tls = native_tls::TlsConnector::new().map_err(|e| e.to_string())?;
    cfg.connect(postgres_native_tls::MakeTlsConnector::new(tls)).map_err(first_line_err)
}

fn first_line_err(e: impl std::fmt::Display) -> String {
    e.to_string().lines().next().unwrap_or("query failed").to_string()
}

/// Run simple-protocol queries on the cached connection. The simple protocol
/// matters: pooled endpoints sit behind pgbouncer, where prepared statements
/// break.
fn with_db<R>(url: &str, f: impl FnOnce(&mut Client) -> Result<R, String>) -> Result<R, String> {
    let mut guard = CLIENT.lock().unwrap();
    let stale = !matches!(&*guard, Some((u, c)) if u == url && !c.is_closed());
    if stale {
        *guard = Some((url.to_string(), connect(url)?));
    }
    let (_, client) = guard.as_mut().unwrap();
    let r = f(client);
    if r.is_err() && client.is_closed() {
        *guard = None;
    }
    r
}

fn rows(client: &mut Client, sql: &str) -> Result<Vec<SimpleQueryRow>, String> {
    Ok(client
        .simple_query(sql)
        .map_err(first_line_err)?
        .into_iter()
        .filter_map(|m| match m {
            SimpleQueryMessage::Row(r) => Some(r),
            _ => None,
        })
        .collect())
}

/// SQL string literal. With standard_conforming_strings (the default) a
/// doubled quote is the only escape needed; NULs are dropped outright.
fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\0', "").replace('\'', "''"))
}

fn g(r: &SimpleQueryRow, k: &str) -> Option<String> {
    r.try_get(k).ok().flatten().map(String::from)
}
fn gi(r: &SimpleQueryRow, k: &str) -> i64 {
    g(r, k).and_then(|v| v.parse::<f64>().ok()).map(|f| f as i64).unwrap_or(0)
}

/* ── Status model ──────────────────────────────────────────────────────── */

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Ok,
    Warn,
    Down,
    Off,
}

#[derive(Debug, Clone)]
pub struct Health {
    pub status: Stage,
    pub detail: Option<String>,
}

impl Health {
    fn new(status: Stage, detail: impl Into<String>) -> Self {
        Self { status, detail: Some(detail.into()) }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DbStats {
    pub latency_ms: Option<i64>,
    pub entries: i64,
    pub entries_24h: i64,
    pub last_entry_at: Option<i64>,
    pub repos: i64,
    pub open_follow_ups: i64,
}

#[derive(Debug, Clone)]
pub struct EntryRow {
    pub id: String,
    pub created_at: i64,
    pub repo: String,
    pub agent: String,
    pub intent: String,
}

#[derive(Debug, Clone)]
pub struct FollowUp {
    pub id: String,
    pub created_at: i64,
    pub repo: String,
    pub body: String,
}

#[derive(Debug, Clone)]
pub struct TaskRow {
    pub id: String,
    pub kind: String,
    pub title: Option<String>,
    pub status: String,
    pub created_at: i64,
    pub claimed_by: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct TaskStats {
    pub pending: i64,
    pub claimed: i64,
    pub stale_claims: i64,
    pub failed_24h: i64,
    pub recent: Vec<TaskRow>,
}

#[derive(Debug, Clone)]
pub struct Status {
    pub at: i64,
    pub capture: Health,
    pub spool: Health,
    pub spool_waiting: usize,
    pub db: Health,
    pub db_stats: DbStats,
    pub clawd: Health,
    pub clawd_workers: i64,
    pub clawd_active: i64,
    pub explorer: Health,
    pub tasks: Option<TaskStats>,
    pub runs_active: i64,
    pub recent_entries: Vec<EntryRow>,
    pub follow_ups: Vec<FollowUp>,
    /// When the drainer last saved a turn, by its own account.
    pub drained_at: Option<i64>,
}

/* ── Drainer verdict ───────────────────────────────────────────────────── */

/// The drainer's own record of how its last run went, written by
/// agent-log-db (`scripts/lib/health.mjs`). The Stop hook runs the drainer
/// with its output discarded, so this file is the only place a failure shows.
#[derive(Debug, Clone, Default, serde::Deserialize)]
struct DrainVerdict {
    ok: Option<bool>,
    kind: Option<String>,
    error: Option<String>,
    failing_since: Option<String>,
    last_ok_at: Option<String>,
}

fn drain_verdict() -> Option<DrainVerdict> {
    let raw = std::fs::read_to_string(agent_log_home().join("drain-status.json")).ok()?;
    serde_json::from_str(&raw).ok()
}

fn iso_ms(ts: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(ts).ok().map(|t| t.timestamp_millis())
}

fn span(ms: i64) -> String {
    let m = (ms / 60_000).max(0);
    match m {
        0..=89 => format!("{m}m"),
        90..=2159 => format!("{}h", (m + 30) / 60),
        _ => format!("{}d", (m + 720) / 1440),
    }
}

/// Turns that were captured but are not reaching the database.
#[derive(Debug, Clone, PartialEq)]
pub struct PipelineAlert {
    pub headline: String,
    pub fix: String,
}

/// How long a manifest may wait with no verdict before the drainer is
/// presumed not to be running at all.
const STALLED: Duration = Duration::from_secs(30 * 60);

fn alert_for(waiting: usize, oldest: Duration, verdict: Option<&DrainVerdict>) -> Option<PipelineAlert> {
    if waiting == 0 {
        return None;
    }
    let turns = format!("{waiting} turn{}", if waiting == 1 { "" } else { "s" });
    if let Some(v) = verdict.filter(|v| v.ok == Some(false)) {
        let since = v.failing_since.as_deref().and_then(iso_ms).map(|t| now_ms() - t).filter(|d| *d > 90_000);
        let (why, fix) = match v.kind.as_deref() {
            Some("auth") => ("the Claude login the summarizer uses has expired".to_string(), "Run /login in Claude Code, then run the drainer from Memory."),
            Some("limit") => ("the summarizer hit a usage limit".to_string(), "It retries on the next turn once the limit resets."),
            _ => (
                format!("the summarizer is failing ({})", crate::util::truncate(v.error.as_deref().unwrap_or("unknown error"), 140)),
                "Run the drainer from Memory to see its output.",
            ),
        };
        return Some(PipelineAlert {
            headline: format!("{turns} not saved to memory — {why}{}.", since.map(|d| format!(" (failing for {})", span(d))).unwrap_or_default()),
            fix: fix.into(),
        });
    }
    (oldest > STALLED).then(|| PipelineAlert {
        headline: format!("{turns} waiting {} to be saved to memory — the summarizer has not run.", span(oldest.as_millis() as i64)),
        fix: "Run the drainer from Memory.".into(),
    })
}

/// Is captured work failing to reach memory? Reads two local files and
/// nothing else, so it is cheap enough to poll from anywhere in the app.
pub fn pipeline_alert() -> Option<PipelineAlert> {
    let files = spool_files()?;
    let oldest = oldest_age(&files);
    alert_for(files.len(), oldest, drain_verdict().as_ref())
}

/* ── Probes ────────────────────────────────────────────────────────────── */

fn probe_capture() -> Health {
    match std::fs::read_to_string(home().join(".claude/settings.json")) {
        Ok(s) if s.contains("stop-hook.mjs") && s.contains(crate::integration::SHIM_NAME) => {
            Health::new(Stage::Ok, "Stop hook installed (via DevDeck's launcher)")
        }
        Ok(s) if s.contains("stop-hook.mjs") => Health::new(Stage::Ok, "Stop hook installed (points at a checkout)"),
        Ok(_) => Health::new(Stage::Down, "Stop hook missing from ~/.claude/settings.json"),
        Err(_) => Health::new(Stage::Off, "~/.claude/settings.json not readable"),
    }
}

fn spool_files() -> Option<Vec<PathBuf>> {
    let rd = std::fs::read_dir(spool_dir()).ok()?;
    Some(
        rd.flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().map(|x| x == "json").unwrap_or(false))
            .collect(),
    )
}

fn oldest_age(files: &[PathBuf]) -> Duration {
    files
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok()?.modified().ok())
        .min()
        .and_then(|t| t.elapsed().ok())
        .unwrap_or_default()
}

/// Claims a crashed drainer never released. Deliberately not retried (a
/// retry could log the turn twice), so they stay until someone looks.
fn stuck_claims() -> usize {
    std::fs::read_dir(spool_dir())
        .map(|rd| rd.flatten().filter(|e| e.path().extension().map(|x| x == "processing").unwrap_or(false)).count())
        .unwrap_or(0)
}

fn probe_spool() -> (Health, usize) {
    let Some(files) = spool_files() else { return (Health::new(Stage::Off, "No spool directory"), 0) };
    let stuck = stuck_claims();
    let stuck_note = if stuck > 0 { format!(" · {stuck} abandoned claim{} (.processing)", if stuck == 1 { "" } else { "s" }) } else { String::new() };
    if files.is_empty() {
        // Abandoned claims are never retried, so they need a person: say so
        // instead of reporting a clean spool.
        let stage = if stuck > 0 { Stage::Warn } else { Stage::Ok };
        return (Health::new(stage, format!("Drained{stuck_note}")), 0);
    }
    let oldest = oldest_age(&files);
    if let Some(a) = alert_for(files.len(), oldest, drain_verdict().as_ref()) {
        return (Health::new(Stage::Down, format!("{} {}{stuck_note}", a.headline, a.fix)), files.len());
    }
    let mins = oldest.as_secs() / 60;
    let slow = oldest > Duration::from_secs(600);
    let detail = format!(
        "{} waiting · oldest {}m{}{stuck_note}",
        files.len(),
        if mins < 1 { "<1".into() } else { mins.to_string() },
        if slow { " — the drainer has not picked these up yet" } else { "" }
    );
    (Health::new(if slow { Stage::Warn } else { Stage::Ok }, detail), files.len())
}

fn http_get(url: &str, timeout: Duration) -> Result<(u16, String), String> {
    let agent = ureq::AgentBuilder::new().timeout(timeout).build();
    match agent.get(url).call() {
        Ok(r) => {
            let code = r.status();
            Ok((code, r.into_string().unwrap_or_default()))
        }
        Err(ureq::Error::Status(code, r)) => Ok((code, r.into_string().unwrap_or_default())),
        Err(e) => Err(e.to_string()),
    }
}

fn probe_clawd() -> (Health, i64, i64) {
    let url = clawd_url();
    match http_get(&format!("{url}/api/health"), Duration::from_millis(1500)) {
        Ok((code, _)) if !(200..300).contains(&code) => (Health::new(Stage::Warn, format!("Health returned HTTP {code}")), 0, 0),
        Ok((_, body)) => {
            let h: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
            let workers = h.get("workers").and_then(|v| v.as_i64()).unwrap_or(0);
            let active = h.get("active").and_then(|v| v.as_i64()).unwrap_or(0);
            if h.get("queueEnabled") == Some(&serde_json::Value::Bool(false)) {
                return (Health::new(Stage::Warn, "Up, but queue disabled"), workers, active);
            }
            if h.get("execEnabled") == Some(&serde_json::Value::Bool(false)) {
                return (Health::new(Stage::Warn, "Up, but exec disabled"), workers, active);
            }
            let detail = format!("{workers} worker{} · {active} active", if workers == 1 { "" } else { "s" });
            (Health::new(Stage::Ok, detail), workers, active)
        }
        Err(_) => (Health::new(Stage::Down, crate::sidecars::down_hint(crate::sidecars::Sidecar::Clawd)), 0, 0),
    }
}

fn probe_explorer() -> Health {
    match http_get(&explorer_url(), Duration::from_millis(1200)) {
        Ok((code, _)) if (200..300).contains(&code) => Health { status: Stage::Ok, detail: None },
        Ok((code, _)) => Health::new(Stage::Warn, format!("HTTP {code}")),
        Err(_) => Health::new(Stage::Down, crate::sidecars::down_hint(crate::sidecars::Sidecar::Explorer)),
    }
}

struct DbReadings {
    db: Health,
    stats: DbStats,
    tasks: Option<TaskStats>,
    runs_active: i64,
    recent: Vec<EntryRow>,
    follow_ups: Vec<FollowUp>,
}

fn probe_db() -> DbReadings {
    let mut out = DbReadings {
        db: Health::new(Stage::Off, ""),
        stats: DbStats::default(),
        tasks: None,
        runs_active: 0,
        recent: vec![],
        follow_ups: vec![],
    };
    let Some(url) = database_url() else {
        out.db.detail = Some(format!("No connection string — expected in {}/.env", repo_dir().display()));
        return out;
    };

    let t0 = Instant::now();
    if let Err(e) = with_db(&url, |c| rows(c, "select 1").map(|_| ())) {
        out.db = Health::new(Stage::Down, e);
        return out;
    }
    let latency = t0.elapsed().as_millis() as i64;
    out.db = Health::new(Stage::Ok, format!("{latency}ms"));
    out.stats.latency_ms = Some(latency);

    // Independent reads; a missing grant on one must not blank the others.
    let _ = with_db(&url, |c| {
        if let Ok(r) = rows(
            c,
            "select (select count(*)::int from entries) as entries,
                    (select count(*)::int from entries where created_at > now() - interval '24 hours') as entries_24h,
                    (select extract(epoch from max(created_at)) * 1000 from entries) as last_entry_at,
                    (select count(*)::int from repos) as repos,
                    (select count(*)::int from follow_ups where status = 'open') as open_follow_ups",
        ) {
            if let Some(r) = r.first() {
                out.stats.entries = gi(r, "entries");
                out.stats.entries_24h = gi(r, "entries_24h");
                out.stats.last_entry_at = g(r, "last_entry_at").and_then(|v| v.parse::<f64>().ok()).map(|f| f as i64);
                out.stats.repos = gi(r, "repos");
                out.stats.open_follow_ups = gi(r, "open_follow_ups");
            }
        }
        if let Ok(r) = rows(
            c,
            "select e.id, extract(epoch from e.created_at) * 1000 as created_at, r.slug as repo, e.agent, e.intent
               from entries e join repos r on r.id = e.repo_id order by e.created_at desc limit 8",
        ) {
            out.recent = r
                .iter()
                .map(|r| EntryRow {
                    id: g(r, "id").unwrap_or_default(),
                    created_at: gi(r, "created_at"),
                    repo: g(r, "repo").unwrap_or_default(),
                    agent: g(r, "agent").unwrap_or_default(),
                    intent: g(r, "intent").unwrap_or_default(),
                })
                .collect();
        }
        if let Ok(r) = rows(
            c,
            "select f.id, extract(epoch from f.created_at) * 1000 as created_at, r.slug as repo, f.body
               from follow_ups f join entries e on e.id = f.entry_id join repos r on r.id = e.repo_id
              where f.status = 'open' order by f.created_at desc limit 8",
        ) {
            out.follow_ups = r
                .iter()
                .map(|r| FollowUp {
                    id: g(r, "id").unwrap_or_default(),
                    created_at: gi(r, "created_at"),
                    repo: g(r, "repo").unwrap_or_default(),
                    body: g(r, "body").unwrap_or_default(),
                })
                .collect();
        }
        if let Ok(r) = rows(
            c,
            "select count(*) filter (where status = 'pending' and not cancel_requested)::int as pending,
                    count(*) filter (where status = 'claimed')::int as claimed,
                    count(*) filter (where status = 'claimed' and lease_expires_at < now())::int as stale,
                    count(*) filter (where status = 'failed' and updated_at > now() - interval '24 hours')::int as failed_24h
               from tasks",
        ) {
            if let Some(row) = r.first() {
                let recent = rows(
                    c,
                    "select id, kind, title, status, claimed_by, last_error, extract(epoch from created_at) * 1000 as created_at
                       from tasks order by created_at desc limit 6",
                )
                .map(|rs| {
                    rs.iter()
                        .map(|r| TaskRow {
                            id: g(r, "id").unwrap_or_default(),
                            kind: g(r, "kind").unwrap_or_else(|| "executor".into()),
                            title: g(r, "title"),
                            status: g(r, "status").unwrap_or_default(),
                            created_at: gi(r, "created_at"),
                            claimed_by: g(r, "claimed_by"),
                            last_error: g(r, "last_error"),
                        })
                        .collect()
                })
                .unwrap_or_default();
                out.tasks = Some(TaskStats {
                    pending: gi(row, "pending"),
                    claimed: gi(row, "claimed"),
                    stale_claims: gi(row, "stale"),
                    failed_24h: gi(row, "failed_24h"),
                    recent,
                });
            }
        }
        if let Ok(r) = rows(c, "select count(*)::int as active from runs where status = 'running'") {
            out.runs_active = r.first().map(|r| gi(r, "active")).unwrap_or(0);
        }
        Ok(())
    });
    out
}

static STATUS_CACHE: Mutex<Option<(Instant, Status)>> = Mutex::new(None);

pub fn status(force: bool) -> Status {
    if !force {
        if let Some((at, s)) = STATUS_CACHE.lock().unwrap().as_ref() {
            if at.elapsed() < Duration::from_secs(8) {
                return s.clone();
            }
        }
    }
    let clawd = std::thread::spawn(probe_clawd);
    let explorer = std::thread::spawn(probe_explorer);
    let db = std::thread::spawn(probe_db);
    let capture = probe_capture();
    let (spool, waiting) = probe_spool();
    let (clawd, workers, active) = clawd.join().unwrap_or((Health::new(Stage::Down, "probe failed"), 0, 0));
    let explorer = explorer.join().unwrap_or(Health::new(Stage::Down, "probe failed"));
    let d = db.join().unwrap_or(DbReadings {
        db: Health::new(Stage::Down, "probe failed"),
        stats: DbStats::default(),
        tasks: None,
        runs_active: 0,
        recent: vec![],
        follow_ups: vec![],
    });
    let s = Status {
        at: now_ms(),
        capture,
        spool,
        spool_waiting: waiting,
        db: d.db,
        db_stats: d.stats,
        clawd,
        clawd_workers: workers,
        clawd_active: active,
        explorer,
        tasks: d.tasks,
        runs_active: d.runs_active,
        recent_entries: d.recent,
        follow_ups: d.follow_ups,
        drained_at: drain_verdict().and_then(|v| v.last_ok_at).as_deref().and_then(iso_ms),
    };
    *STATUS_CACHE.lock().unwrap() = Some((Instant::now(), s.clone()));
    s
}

/* ── Recall ────────────────────────────────────────────────────────────── */

#[derive(Debug, Clone)]
pub struct RecallHit {
    pub id: String,
    pub created_at: i64,
    pub repo: String,
    pub agent: String,
    pub intent: String,
    pub reasoning: Option<String>,
    pub files: Vec<String>,
}

/// Full-text recall over the weighted tsvector agent-log-db maintains. Repo
/// scoping is fuzzy on purpose: slugs are "owner/repo" while projects are
/// directory names, so either spelling matches and others still rank.
pub fn recall(query: &str, project: Option<&str>, limit: usize) -> Result<Vec<RecallHit>, String> {
    let url = database_url().ok_or("agent-log database not configured")?;
    let q = lit(query);
    let p = project.map(lit).unwrap_or_else(|| "null".into());
    let sql = format!(
        "with scoped as (
           select e.id, extract(epoch from e.created_at) * 1000 as created_ms, e.created_at, e.agent, e.intent,
                  e.reasoning, e.changes::text as changes, r.slug,
                  ts_rank(e.search_tsv, websearch_to_tsquery('english', {q})) as rank,
                  ({p}::text is not null and (r.slug = {p} or r.slug like '%/' || {p})) as in_project
             from entries e join repos r on r.id = e.repo_id
            where e.search_tsv @@ websearch_to_tsquery('english', {q}) and e.superseded_by is null)
         select * from scoped
          order by (case when in_project then 1 else 0 end) desc, rank desc, created_at desc
          limit {limit}"
    );
    with_db(&url, |c| {
        let rs = rows(c, &sql)?;
        Ok(rs
            .iter()
            .map(|r| {
                let changes: serde_json::Value = g(r, "changes").and_then(|c| serde_json::from_str(&c).ok()).unwrap_or_default();
                let files = changes
                    .as_array()
                    .map(|a| a.iter().filter_map(|c| c.get("path").and_then(|p| p.as_str()).map(String::from)).take(6).collect())
                    .unwrap_or_default();
                let reasoning = g(r, "reasoning").map(|t| {
                    if t.chars().count() > 600 {
                        format!("{}…", t.chars().take(600).collect::<String>())
                    } else {
                        t
                    }
                });
                RecallHit {
                    id: g(r, "id").unwrap_or_default(),
                    created_at: gi(r, "created_ms"),
                    repo: g(r, "slug").unwrap_or_default(),
                    agent: g(r, "agent").unwrap_or_default(),
                    intent: g(r, "intent").unwrap_or_default(),
                    reasoning,
                    files,
                }
            })
            .collect())
    })
}

/// Attached memory entries rendered into the prompt the agent receives.
pub fn format_recall_context(hits: &[RecallHit]) -> String {
    let lines: Vec<String> = hits
        .iter()
        .map(|h| {
            let mut parts = vec![format!("- [{} · {}] {}", crate::util::iso_date(h.created_at), h.repo, h.intent)];
            if let Some(r) = &h.reasoning {
                parts.push(format!("  Why: {r}"));
            }
            if !h.files.is_empty() {
                parts.push(format!("  Touched: {}", h.files.join(", ")));
            }
            parts.join("\n")
        })
        .collect();
    format!("## Context from past agent work (shared memory)\n{}", lines.join("\n"))
}

/* ── Drain ─────────────────────────────────────────────────────────────── */

/// The Stop hook launches the drainer with output discarded, so a failing
/// drainer fails invisibly. This runner keeps its output for the Memory pane.
#[derive(Debug, Clone, Default)]
pub struct DrainState {
    pub running: bool,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    pub exit_code: Option<i32>,
    pub spool_before: Option<usize>,
    pub lines: Vec<String>,
}

fn drain_slot() -> &'static Arc<Mutex<DrainState>> {
    static S: OnceLock<Arc<Mutex<DrainState>>> = OnceLock::new();
    S.get_or_init(|| Arc::new(Mutex::new(DrainState::default())))
}

pub fn drain_state() -> DrainState {
    drain_slot().lock().unwrap().clone()
}

fn push_lines(st: &Mutex<DrainState>, chunk: &str) {
    let mut s = st.lock().unwrap();
    for l in chunk.lines().filter(|l| !l.trim().is_empty()) {
        s.lines.push(l.to_string());
    }
    let n = s.lines.len();
    if n > 200 {
        s.lines.drain(0..n - 200);
    }
}

/// Start a drain. Returns false when one is already running.
pub fn start_drain() -> bool {
    let slot = drain_slot().clone();
    {
        let mut s = slot.lock().unwrap();
        if s.running {
            return false;
        }
        *s = DrainState {
            running: true,
            started_at: Some(now_ms()),
            spool_before: Some(spool_files().map(|f| f.len()).unwrap_or(0)),
            ..Default::default()
        };
    }
    let dir = repo_dir();
    let mut cmd = Command::new(crate::config::node_bin());
    if let Some(env) = env_file() {
        cmd.arg(format!("--env-file={}", env.display()));
    }
    cmd.arg(dir.join("scripts/summarize.mjs"))
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("PATH", crate::config::login_path());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            push_lines(&slot, &format!("Failed to start: {e}"));
            let mut s = slot.lock().unwrap();
            s.running = false;
            s.ended_at = Some(now_ms());
            return true;
        }
    };
    for pipe in [child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>), child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>)]
        .into_iter()
        .flatten()
    {
        let slot = slot.clone();
        let mut pipe = pipe;
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = pipe.read(&mut buf) {
                if n == 0 {
                    break;
                }
                push_lines(&slot, &String::from_utf8_lossy(&buf[..n]));
                crate::bg::repaint();
            }
        });
    }
    std::thread::spawn(move || {
        use wait_timeout::ChildExt;
        // A month-sized spool takes a while; give it 45 minutes.
        let status = match child.wait_timeout(Duration::from_secs(45 * 60)) {
            Ok(Some(s)) => Some(s),
            _ => {
                push_lines(&slot, "Timed out after 45 minutes — killed.");
                let _ = child.kill();
                child.wait().ok()
            }
        };
        let mut s = slot.lock().unwrap();
        s.running = false;
        s.ended_at = Some(now_ms());
        s.exit_code = status.and_then(|s| s.code());
        crate::bg::repaint();
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn literal_escaping() {
        assert_eq!(lit("it's"), "'it''s'");
        assert_eq!(lit("a\0b"), "'ab'");
    }
    #[test]
    fn alerts_only_when_turns_are_stranded() {
        let failing = DrainVerdict { ok: Some(false), kind: Some("auth".into()), error: Some("Failed to authenticate".into()), ..Default::default() };
        let healthy = DrainVerdict { ok: Some(true), ..Default::default() };
        let fresh = Duration::from_secs(20);
        let old = Duration::from_secs(3 * 3600);

        // Nothing waiting is never an alert, whatever the last verdict said.
        assert_eq!(alert_for(0, old, Some(&failing)), None);
        // A turn spooled seconds ago is just the drainer not having run yet.
        assert_eq!(alert_for(2, fresh, Some(&healthy)), None);
        assert_eq!(alert_for(2, fresh, None), None);

        let a = alert_for(12, fresh, Some(&failing)).unwrap();
        assert!(a.headline.starts_with("12 turns not saved to memory"), "{}", a.headline);
        assert!(a.headline.contains("login"), "{}", a.headline);
        assert!(a.fix.contains("/login"));

        // No verdict at all, but work has been sitting there for hours.
        let a = alert_for(1, old, None).unwrap();
        assert_eq!(a.headline, "1 turn waiting 3h to be saved to memory — the summarizer has not run.");
    }

    #[test]
    fn env_parse() {
        let e = parse_env("# c\nDATABASE_URL_OWNER = postgres://x\nFOO=bar\n");
        assert_eq!(e.get("DATABASE_URL_OWNER").map(|s| s.as_str()), Some("postgres://x"));
    }
}
