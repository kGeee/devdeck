//! Live approvals: a run asks, you answer in the app, the run continues.
//!
//! Claude Code routes a permission prompt it cannot settle itself to
//! DevDeck's `approve` MCP tool (see orch/bridge.rs). The bridge thread
//! checks the project's rules first; only what they don't cover lands here,
//! where it waits until you answer, the run stops, or an hour passes.

use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    pub id: u64,
    pub run: String,
    pub project: String,
    /// Claude's tool name: Bash, WebFetch, an MCP tool…
    pub tool: String,
    /// The shell command, for Bash.
    pub command: Option<String>,
    /// A short description of anything else (a URL, a path).
    pub detail: Option<String>,
    /// The rule "Always allow" would save.
    pub suggestion: String,
    pub asked_at: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Once,
    /// Allow, and save this rule for the project.
    Always(String),
    Deny,
}

struct State {
    next: u64,
    waiting: Vec<(Pending, Option<Decision>)>,
}

static STATE: Mutex<State> = Mutex::new(State { next: 1, waiting: Vec::new() });
static CHANGED: Condvar = Condvar::new();

/// Longest a run waits for you before the request is denied.
const WAIT: Duration = Duration::from_secs(3600);

/// What is waiting on you now, oldest first.
pub fn pending() -> Vec<Pending> {
    STATE.lock().unwrap().waiting.iter().filter(|(_, d)| d.is_none()).map(|(p, _)| p.clone()).collect()
}

pub fn pending_for(run: &str) -> Vec<Pending> {
    pending().into_iter().filter(|p| p.run == run).collect()
}

/// Answer one request. Returns false when it was no longer waiting.
pub fn answer(id: u64, d: Decision) -> bool {
    let mut s = STATE.lock().unwrap();
    let Some(slot) = s.waiting.iter_mut().find(|(p, d)| p.id == id && d.is_none()) else { return false };
    slot.1 = Some(d);
    CHANGED.notify_all();
    true
}

/// Ask and wait. `still_live` is polled so a stopped run stops waiting.
pub fn ask(mut p: Pending, still_live: impl Fn() -> bool) -> Decision {
    let id = {
        let mut s = STATE.lock().unwrap();
        p.id = s.next;
        s.next += 1;
        s.waiting.push((p.clone(), None));
        p.id
    };
    crate::bg::repaint();
    notify(&p);
    let started = Instant::now();
    let mut s = STATE.lock().unwrap();
    let decision = loop {
        if let Some(d) = s.waiting.iter().find(|(q, _)| q.id == id).and_then(|(_, d)| d.clone()) {
            break d;
        }
        if started.elapsed() > WAIT {
            break Decision::Deny;
        }
        drop(s);
        let live = still_live();
        s = STATE.lock().unwrap();
        if !live {
            break Decision::Deny;
        }
        s = CHANGED.wait_timeout(s, Duration::from_millis(700)).unwrap().0;
    };
    s.waiting.retain(|(q, _)| q.id != id);
    drop(s);
    crate::bg::repaint();
    decision
}

/// For the screenshot walk: a request that waits on nothing, so the cards
/// can be seen without a real run paused on them.
pub fn preview(mut p: Pending) {
    let mut s = STATE.lock().unwrap();
    p.id = s.next;
    s.next += 1;
    s.waiting.push((p, None));
}

/// A macOS notification, so a request is seen when DevDeck is in the background.
fn notify(p: &Pending) {
    let what = p.command.as_deref().or(p.detail.as_deref()).unwrap_or(&p.tool);
    let body = format!("{} wants to run: {}", p.project, crate::util::truncate(what, 90));
    let script = format!(
        "display notification {} with title \"DevDeck needs your OK\"",
        applescript_string(&body)
    );
    let _ = std::process::Command::new("osascript").args(["-e", &script]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
}

fn applescript_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The command or a one-line description of a tool call's input.
pub fn describe(tool: &str, input: &Value) -> (Option<String>, Option<String>) {
    let s = |k: &str| input.get(k).and_then(|v| v.as_str()).map(String::from);
    match tool {
        "Bash" => (s("command"), s("description")),
        "WebFetch" => (None, s("url")),
        "WebSearch" => (None, s("query")),
        _ => (None, s("file_path").or_else(|| s("path")).or_else(|| s("url")).or_else(|| Some(crate::util::truncate(&input.to_string(), 160)))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_reaches_the_waiting_run() {
        let p = Pending { id: 0, run: "r-test".into(), project: "p".into(), tool: "Bash".into(), command: Some("npm test".into()), detail: None, suggestion: "Bash(npm test:*)".into(), asked_at: 0 };
        let h = std::thread::spawn(move || ask(p, || true));
        let id = loop {
            if let Some(q) = pending_for("r-test").first() {
                break q.id;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(answer(id, Decision::Always("Bash(npm test:*)".into())));
        assert_eq!(h.join().unwrap(), Decision::Always("Bash(npm test:*)".into()));
        assert!(pending_for("r-test").is_empty());
        assert!(!answer(id, Decision::Deny), "a settled request can't be answered twice");
    }

    #[test]
    fn a_stopped_run_stops_waiting() {
        let p = Pending { id: 0, run: "r-gone".into(), project: "p".into(), tool: "Bash".into(), command: None, detail: None, suggestion: "Bash".into(), asked_at: 0 };
        assert_eq!(ask(p, || false), Decision::Deny);
    }

    #[test]
    fn describes_common_tools() {
        let (c, d) = describe("Bash", &serde_json::json!({"command": "npm test", "description": "Run tests"}));
        assert_eq!((c.as_deref(), d.as_deref()), (Some("npm test"), Some("Run tests")));
        assert_eq!(describe("WebFetch", &serde_json::json!({"url": "https://x"})).1.as_deref(), Some("https://x"));
    }
}
