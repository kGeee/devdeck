//! Gemini workers for a Claude orchestrator.
//!
//! A Claude run launched with Gemini workers gets one extra MCP server:
//! this same binary, started as `devdeck mcp-gemini`. Its single tool,
//! `delegate_gemini`, does not run Gemini itself. It passes the task over a
//! Unix socket to the DevDeck app, which starts an ordinary Gemini run
//! through the agent manager — so the worker shows in the Agents pane and the
//! graph, threaded under its orchestrator, with its own log and resume — and
//! replies with the worker's final report once it settles.
//!
//!   claude (fable) ──stdio MCP──▶ devdeck mcp-gemini ──socket──▶ DevDeck app
//!                                                                  └─▶ gemini -o stream-json
//!
//! Limits the app enforces, not the model: a worker never gets more access
//! than its orchestrator (`cap_mode`), and is cancelled when the orchestrator
//! run stops.
//!
//! The same server also answers Claude Code's permission prompts for every
//! "Make changes" run (`--permission-prompt-tool mcp__devdeck__approve`):
//! the project's rules decide first (agents/access.rs), and anything they
//! don't cover waits for you in the app (agents/approvals.rs).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::agents::manager::{agents, StartOpts};
use crate::agents::types::{AgentStatus, Mode, Provider};
use crate::util::truncate;

pub const SUBCOMMAND: &str = "mcp-gemini";
const ENV_PARENT: &str = "DEVDECK_PARENT_RUN";
const ENV_SOCKET: &str = "DEVDECK_BRIDGE";
const ENV_GEMINI: &str = "DEVDECK_GEMINI";
/// The tool Claude Code calls with a permission prompt.
pub const APPROVE_TOOL: &str = "mcp__devdeck__approve";
/// A worker's report handed back to the orchestrator, at most.
const MAX_REPORT: usize = 24_000;

pub fn socket_path() -> PathBuf {
    crate::config::data_dir().join("bridge.sock")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Delegate {
    pub parent: String,
    pub task: String,
    #[serde(default)]
    pub mode: Option<Mode>,
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Outcome {
    pub run: Option<String>,
    pub status: String,
    pub result: Option<String>,
    pub error: Option<String>,
}

impl Outcome {
    fn refused(why: impl Into<String>) -> Self {
        Self { run: None, status: "refused".into(), result: None, error: Some(why.into()) }
    }
}

fn rank(m: Mode) -> u8 {
    match m {
        Mode::Plan => 0,
        Mode::Edit => 1,
        Mode::Full => 2,
    }
}

/// A worker gets what it asks for, up to its orchestrator's own access.
pub fn cap_mode(asked: Mode, cap: Mode) -> Mode {
    if rank(asked) <= rank(cap) {
        asked
    } else {
        cap
    }
}

/* ── App side: the socket ─────────────────────────────────────────────── */

/// Listen for delegations for as long as the app runs. One thread per
/// connection: a delegation holds its connection until the worker settles.
pub fn serve() {
    let path = socket_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("devdeck: Gemini bridge unavailable ({}): {e}", path.display());
            return;
        }
    };
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    for conn in listener.incoming().flatten() {
        std::thread::spawn(move || handle(conn));
    }
}

fn handle(mut conn: UnixStream) {
    let mut line = String::new();
    let Ok(read) = conn.try_clone() else { return };
    if BufReader::new(read).read_line(&mut line).is_err() {
        return;
    }
    if let Ok(v) = serde_json::from_str::<Value>(&line) {
        if v.get("kind").and_then(|k| k.as_str()) == Some("approve") {
            let run = v.get("run").and_then(|r| r.as_str()).unwrap_or("");
            let tool = v.get("tool").and_then(|t| t.as_str()).unwrap_or("");
            let input = v.get("input").cloned().unwrap_or(json!({}));
            let _ = writeln!(conn, "{}", approve(run, tool, input));
            return;
        }
    }
    let out = match serde_json::from_str::<Delegate>(&line) {
        Ok(d) => delegate(d),
        Err(e) => Outcome::refused(format!("Bad request: {e}")),
    };
    let _ = writeln!(conn, "{}", serde_json::to_string(&out).unwrap_or_default());
}

/// Settle one permission prompt: the project's rules first, then you.
/// Returns Claude Code's reply: `{"behavior":"allow","updatedInput":…}` or
/// `{"behavior":"deny","message":…}`.
pub fn approve(run: &str, tool: &str, input: Value) -> Value {
    use crate::agents::{access, approvals};
    let allow = |input: Value| json!({ "behavior": "allow", "updatedInput": input });
    let deny = |why: &str| json!({ "behavior": "deny", "message": why });
    let mgr = agents();
    let Some(s) = mgr.load(run) else {
        return deny("DevDeck does not know this run, so nobody can approve this.");
    };
    let (command, detail) = approvals::describe(tool, &input);
    let rules = access::load(&s.project, &s.cwd);
    match rules.decide(tool, command.as_deref()) {
        Some(true) => return allow(input),
        Some(false) => return deny("A rule in DevDeck's Access settings for this project denies this."),
        None => {}
    }
    if !rules.ask_live {
        return deny("This isn't on the project's allowed list, and live approvals are off. Ask the person to allow it in DevDeck's Access settings.");
    }
    let p = approvals::Pending {
        id: 0,
        run: run.to_string(),
        project: s.project.clone(),
        tool: tool.to_string(),
        suggestion: access::suggest(tool, command.as_deref()),
        command,
        detail,
        asked_at: crate::util::now_ms(),
    };
    let id = run.to_string();
    match approvals::ask(p, move || agents().snapshot(&id).map(|(_, s)| s.status.live()).unwrap_or(false)) {
        approvals::Decision::Once => allow(input),
        approvals::Decision::Always(rule) => {
            if let Err(e) = access::allow_always(&s.project, &rule) {
                eprintln!("devdeck: could not save the rule {rule}: {e}");
            }
            allow(input)
        }
        approvals::Decision::Deny => deny("The person declined this in DevDeck. Don't try it again another way; carry on without it or explain what you needed."),
    }
}

/// Start a Gemini worker for a live orchestrator run and wait for it.
pub fn delegate(d: Delegate) -> Outcome {
    let mgr = agents();
    let Some(parent) = mgr.load(&d.parent) else {
        return Outcome::refused("DevDeck does not know this orchestrator run.");
    };
    if !parent.status.live() {
        return Outcome::refused("The orchestrator run is no longer running.");
    }
    let Some(gem) = parent.ext.agent_setup.as_ref().and_then(|s| s.gemini.clone()) else {
        return Outcome::refused("This run was not started with Gemini workers.");
    };
    if d.task.trim().is_empty() {
        return Outcome::refused("The task is empty.");
    }
    let cap = parent.mode.unwrap_or(Mode::Plan);
    let mode = cap_mode(d.mode.unwrap_or(cap), cap);
    if mode == Mode::Plan {
        return Outcome::refused(
            "Gemini workers cannot run read-only: the Antigravity CLI has no headless mode that allows reading but not writing. \
             Read the files yourself, or run the orchestrator with Edit files or Full access.",
        );
    }
    let model = d.model.filter(|m| !m.trim().is_empty()).or(gem.model);
    let id = match mgr.start(StartOpts {
        provider: Provider::Gemini,
        project: parent.project.clone(),
        cwd: parent.cwd.clone(),
        prompt: d.task,
        mode,
        model,
        parent_run: Some(parent.id.clone()),
        ..Default::default()
    }) {
        Ok(id) => id,
        Err(e) => return Outcome::refused(e),
    };
    loop {
        std::thread::sleep(Duration::from_millis(700));
        let Some(s) = mgr.load(&id) else {
            return Outcome { run: Some(id), status: "lost".into(), result: None, error: Some("The worker run disappeared.".into()) };
        };
        if !s.status.live() {
            return Outcome {
                run: Some(id),
                status: format!("{:?}", s.status).to_lowercase(),
                result: s.result.map(|r| truncate(&r, MAX_REPORT)),
                error: s.error,
            };
        }
        let parent_live = mgr.snapshot(&parent.id).map(|(_, p)| p.status.live()).unwrap_or(false);
        if !parent_live && s.status == AgentStatus::Running {
            mgr.cancel(&id);
        }
    }
}

/* ── Claude side: the MCP server ──────────────────────────────────────── */

fn tool_def() -> Value {
    json!({
        "name": "delegate_gemini",
        "description": "Hand one self-contained task to a Gemini agent working in this run's directory, signed in with the user's Google account. \
Blocks until the agent finishes and returns its final report. The agent sees nothing of this conversation, so state the goal, the files \
involved and how to check the work. Several calls can run at once when their tasks touch different files.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "task": { "type": "string", "description": "The complete task for the Gemini agent." },
                "mode": {
                    "type": "string",
                    "enum": ["edit", "full"],
                    "description": "edit: may edit files in the working directory but not run commands. full: may also run any command. plan (read-only) is refused: Gemini has no read-only mode. Never more than this run's own access; defaults to it."
                },
                "model": { "type": "string", "description": "Gemini model id. Omit to use the one configured in DevDeck." }
            },
            "required": ["task"]
        }
    })
}

fn approve_def() -> Value {
    json!({
        "name": "approve",
        "description": "DevDeck's permission prompt: asks the person in the DevDeck app whether a tool call may run.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "tool_name": { "type": "string" },
                "input": { "type": "object" },
                "tool_use_id": { "type": "string" }
            },
            "required": ["tool_name", "input"]
        }
    })
}

/// Answer one JSON-RPC message that needs no bridge call. `None` for
/// notifications, and for `tools/call`, which the caller runs.
pub fn answer(msg: &Value) -> Option<Value> {
    answer_with(msg, true)
}

pub fn answer_with(msg: &Value, gemini: bool) -> Option<Value> {
    let id = msg.get("id").cloned()?;
    let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let result = match method {
        "initialize" => json!({
            "protocolVersion": msg.pointer("/params/protocolVersion").and_then(|v| v.as_str()).unwrap_or("2025-06-18"),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "devdeck", "version": env!("CARGO_PKG_VERSION") }
        }),
        "tools/list" => {
            let mut tools = vec![approve_def()];
            if gemini {
                tools.push(tool_def());
            }
            json!({ "tools": tools })
        }
        "ping" => json!({}),
        "tools/call" => return None,
        _ => return Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("Unknown method {method}") } })),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn call_bridge(socket: &PathBuf, req: &Delegate) -> Outcome {
    let mut conn = match UnixStream::connect(socket) {
        Ok(c) => c,
        Err(e) => return Outcome::refused(format!("DevDeck is not reachable ({e}). Is the app still open?")),
    };
    if writeln!(conn, "{}", serde_json::to_string(req).unwrap_or_default()).is_err() {
        return Outcome::refused("Could not send the task to DevDeck.");
    }
    let mut line = String::new();
    match BufReader::new(conn).read_line(&mut line) {
        Ok(n) if n > 0 => serde_json::from_str(&line).unwrap_or_else(|e| Outcome::refused(format!("Bad reply from DevDeck: {e}"))),
        _ => Outcome::refused("DevDeck closed the connection before the worker finished."),
    }
}

/// One permission prompt through the app. Any failure denies.
fn ask_bridge(socket: &PathBuf, req: &Value) -> Value {
    let deny = |why: String| json!({ "behavior": "deny", "message": why });
    let mut conn = match UnixStream::connect(socket) {
        Ok(c) => c,
        Err(e) => return deny(format!("DevDeck is not reachable ({e}), so nobody can approve this.")),
    };
    if writeln!(conn, "{req}").is_err() {
        return deny("Could not reach DevDeck.".into());
    }
    let mut line = String::new();
    match BufReader::new(conn).read_line(&mut line) {
        Ok(n) if n > 0 => serde_json::from_str(&line).unwrap_or_else(|e| deny(format!("Bad reply from DevDeck: {e}"))),
        _ => deny("DevDeck closed before answering.".into()),
    }
}

pub fn report(o: &Outcome) -> (String, bool) {
    let ok = o.status == "succeeded";
    let mut text = match &o.run {
        Some(r) => format!("Gemini worker {r}: {}.", o.status),
        None => format!("Gemini worker not started ({}).", o.status),
    };
    if let Some(e) = &o.error {
        text.push_str(&format!("\nError: {e}"));
    }
    match &o.result {
        Some(r) if !r.trim().is_empty() => text.push_str(&format!("\n\n{r}")),
        _ if ok => text.push_str("\n\n(The worker finished without a final message. Check the files it changed.)"),
        _ => {}
    }
    (text, !ok)
}

/// `devdeck mcp-gemini`: an MCP server on stdio, started by Claude Code.
pub fn mcp_main() {
    let parent = std::env::var(ENV_PARENT).unwrap_or_default();
    let socket = std::env::var(ENV_SOCKET).map(PathBuf::from).unwrap_or_else(|_| socket_path());
    let gemini = std::env::var(ENV_GEMINI).map(|v| v == "1").unwrap_or(false);
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let send = |out: &Arc<Mutex<std::io::Stdout>>, v: Value| {
        let mut o = out.lock().unwrap();
        let _ = writeln!(o, "{v}");
        let _ = o.flush();
    };
    let mut pending = Vec::new();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        if let Some(reply) = answer_with(&msg, gemini) {
            send(&out, reply);
            continue;
        }
        if msg.get("method").and_then(|m| m.as_str()) != Some("tools/call") {
            continue;
        }
        let Some(id) = msg.get("id").cloned() else { continue };
        let args = msg.pointer("/params/arguments").cloned().unwrap_or(json!({}));
        if msg.pointer("/params/name").and_then(|n| n.as_str()) == Some("approve") {
            let req = json!({
                "kind": "approve",
                "run": parent,
                "tool": args.get("tool_name").cloned().unwrap_or(json!("")),
                "input": args.get("input").cloned().unwrap_or(json!({})),
            });
            let (out, socket) = (out.clone(), socket.clone());
            pending.push(std::thread::spawn(move || {
                let reply = ask_bridge(&socket, &req);
                send(&out, json!({ "jsonrpc": "2.0", "id": id, "result": { "content": [{ "type": "text", "text": reply.to_string() }] } }));
            }));
            pending.retain(|h| !h.is_finished());
            continue;
        }
        let req = Delegate {
            parent: parent.clone(),
            task: args.get("task").and_then(|t| t.as_str()).unwrap_or("").to_string(),
            mode: args.get("mode").cloned().and_then(|m| serde_json::from_value(m).ok()),
            model: args.get("model").and_then(|m| m.as_str()).map(String::from),
        };
        let (out, socket) = (out.clone(), socket.clone());
        // Workers run in parallel: each call answers on its own thread.
        pending.push(std::thread::spawn(move || {
            let (text, is_error) = report(&call_bridge(&socket, &req));
            send(&out, json!({ "jsonrpc": "2.0", "id": id, "result": { "content": [{ "type": "text", "text": text }], "isError": is_error } }));
        }));
        pending.retain(|h| !h.is_finished());
    }
    // stdin closed: still answer the calls in flight before exiting.
    for h in pending {
        let _ = h.join();
    }
}

/// The `--mcp-config` JSON for a run: DevDeck's own server, with the
/// approval tool and, for an orchestrator, `delegate_gemini`.
pub fn mcp_config(parent_run: &str, gemini: bool) -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    Some(
        json!({
            "mcpServers": {
                "devdeck": {
                    "command": exe.to_string_lossy(),
                    "args": [SUBCOMMAND],
                    "env": { ENV_PARENT: parent_run, ENV_SOCKET: socket_path().to_string_lossy(), ENV_GEMINI: if gemini { "1" } else { "0" } }
                }
            }
        })
        .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workers_never_outrank_their_orchestrator() {
        assert_eq!(cap_mode(Mode::Full, Mode::Edit), Mode::Edit);
        assert_eq!(cap_mode(Mode::Plan, Mode::Full), Mode::Plan);
        assert_eq!(cap_mode(Mode::Edit, Mode::Plan), Mode::Plan);
    }

    #[test]
    fn speaks_mcp() {
        let init = answer(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}})).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        let list = answer(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).unwrap();
        assert_eq!(list["result"]["tools"][0]["name"], "approve");
        assert_eq!(list["result"]["tools"][1]["name"], "delegate_gemini");
        let plain = answer_with(&json!({"jsonrpc":"2.0","id":5,"method":"tools/list"}), false).unwrap();
        assert_eq!(plain["result"]["tools"].as_array().unwrap().len(), 1, "no Gemini tool without Gemini workers");
        assert!(answer(&json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none());
        assert!(answer(&json!({"jsonrpc":"2.0","id":3,"method":"tools/call"})).is_none());
        assert_eq!(answer(&json!({"jsonrpc":"2.0","id":4,"method":"nope"})).unwrap()["error"]["code"], -32601);
    }

    #[test]
    fn reports_read_well() {
        let (t, err) = report(&Outcome { run: Some("r1".into()), status: "succeeded".into(), result: Some("Done.".into()), error: None });
        assert!(!err && t.contains("r1: succeeded") && t.ends_with("Done."));
        let (t, err) = report(&Outcome::refused("No app"));
        assert!(err && t.contains("not started") && t.contains("No app"));
    }
}
