//! Noon tasks: what Noon (the Atlas app) says about the agents it launched,
//! read through its runtime's `tasks` export. DevDeck observes them; it never
//! starts, stops or steers one.
//!
//! A Claude Code task also leaves a transcript, which the terminal importer
//! already shows. Those sessions are matched to their task by working folder
//! (the task's workspace) and labelled with Noon's state, which knows things a
//! transcript cannot say: that the agent is waiting on a permission prompt or
//! a question. A task with no transcript (Codex, or one too old to be listed)
//! becomes a session of its own with a header and no feed.

use std::collections::HashSet;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock};
use std::time::Duration;

use serde::Deserialize;

use super::types::*;
use crate::util::now_ms;

/// The export version this build reads. Another one is refused rather than
/// guessed at.
const SCHEMA: u64 = 1;
pub const ID_PREFIX: &str = "noon-";
/// Noon's own bundle id, for bringing it to the front.
const BUNDLE_ID: &str = "dev.thenoonlight.atlas";
/// Ended tasks older than this are not listed.
const MAX_AGE_MS: i64 = 60 * 24 * 3600 * 1000;

/// How often the app asks Noon for its tasks.
pub const POLL: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Deserialize)]
struct Export {
    schema: u64,
    #[serde(default)]
    projects: Vec<Project>,
    #[serde(default)]
    tasks: Vec<Task>,
}

#[derive(Debug, Clone, Deserialize)]
struct Project {
    id: String,
    path: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct Counts {
    #[serde(default)]
    added: usize,
    #[serde(default)]
    modified: usize,
    #[serde(default)]
    deleted: usize,
}

#[derive(Debug, Clone, Deserialize)]
struct Touch {
    path: String,
}

#[derive(Debug, Clone, Deserialize)]
struct Task {
    session: String,
    project: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    instructions: String,
    #[serde(default)]
    provider: String,
    workspace: String,
    #[serde(default)]
    branch: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    needs: Option<String>,
    #[serde(default)]
    live: bool,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    created_at: i64,
    #[serde(default)]
    ended_at: Option<i64>,
    #[serde(default)]
    failed: bool,
    #[serde(default)]
    files: Option<Counts>,
    #[serde(default)]
    last_touch: Option<Touch>,
}

impl Task {
    fn to_ref(&self) -> NoonRef {
        NoonRef {
            session: self.session.clone(),
            name: self.name.clone(),
            title: self.title.clone(),
            state: self.state.clone(),
            needs: self.needs.clone(),
            branch: self.branch.clone(),
            live: self.live,
            files_changed: self.files.as_ref().map(|c| c.added + c.modified + c.deleted),
        }
    }
}

#[derive(Default)]
struct State {
    /// Bumped whenever what Noon reports changes, so sessions built from it
    /// know to rebuild.
    version: u64,
    /// The export as last printed, to tell a change from a repeat.
    raw: String,
    projects: Vec<Project>,
    tasks: Vec<Task>,
    /// Why there is nothing to show, when a runtime was found but failed.
    error: Option<String>,
}

fn state() -> &'static RwLock<State> {
    static S: OnceLock<RwLock<State>> = OnceLock::new();
    S.get_or_init(|| RwLock::new(State::default()))
}

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// Noon's data folder: `DEVDECK_NOON_DATA`, else the app's own.
fn data_dir() -> PathBuf {
    match std::env::var("DEVDECK_NOON_DATA") {
        Ok(p) if !p.is_empty() => PathBuf::from(p),
        _ => home().join("Library/Application Support").join(BUNDLE_ID),
    }
}

/// The runtime to ask: `DEVDECK_NOON_RUNTIME`, else the installed app's, else
/// a local build of the Atlas checkout.
fn runtime() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("DEVDECK_NOON_RUNTIME") {
        if !p.is_empty() {
            return Some(PathBuf::from(p)).filter(|p| p.is_file());
        }
    }
    let h = home();
    [
        PathBuf::from("/Applications/Noon.app/Contents/MacOS/atlas-runtime"),
        h.join("Applications/Noon.app/Contents/MacOS/atlas-runtime"),
        h.join("dev/atlas/Runtime/target/release/atlas-runtime"),
        h.join("dev/atlas/Runtime/target/debug/atlas-runtime"),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

/// Parse one export. Errors say what a person can act on.
fn parse(text: &str) -> Result<Export, String> {
    let export: Export = serde_json::from_str(text.trim()).map_err(|e| format!("Noon's task list could not be read: {e}"))?;
    if export.schema != SCHEMA {
        return Err(format!("Noon's task list is version {}, and this DevDeck reads version {SCHEMA}", export.schema));
    }
    Ok(export)
}

fn publish(result: Result<(String, Export), String>) {
    let mut s = state().write().unwrap();
    let changed = match result {
        Ok((raw, export)) => {
            let changed = raw != s.raw || s.error.is_some();
            s.raw = raw;
            s.projects = export.projects;
            s.tasks = export.tasks;
            s.error = None;
            changed
        }
        Err(e) => {
            let changed = s.error.as_deref() != Some(&e) || !s.tasks.is_empty();
            s.raw.clear();
            s.projects.clear();
            s.tasks.clear();
            s.error = Some(e);
            changed
        }
    };
    if changed {
        s.version += 1;
        drop(s);
        crate::bg::repaint();
    }
}

/// Ask Noon for its tasks. Quiet when Noon has never run here or no runtime
/// with the export is installed: that is the ordinary case, not an error.
pub fn refresh() {
    let data = data_dir();
    if !data.join("atlas.sqlite3").is_file() {
        publish(Ok((String::new(), Export { schema: SCHEMA, projects: vec![], tasks: vec![] })));
        return;
    }
    let Some(rt) = runtime() else {
        publish(Ok((String::new(), Export { schema: SCHEMA, projects: vec![], tasks: vec![] })));
        return;
    };
    let out = Command::new(&rt).arg("tasks").arg("--data-dir").arg(&data).stdin(Stdio::null()).stderr(Stdio::piped()).output();
    let result = match out {
        Err(e) => Err(format!("Could not run {}: {e}", rt.display())),
        Ok(o) if !o.status.success() => {
            let err = String::from_utf8_lossy(&o.stderr);
            if err.contains("usage:") {
                Err(format!("{} is older than the tasks export. Point DEVDECK_NOON_RUNTIME at a newer atlas-runtime.", rt.display()))
            } else {
                Err(format!("Noon's runtime reported: {}", crate::util::first_line(&err, 200)))
            }
        }
        Ok(o) => {
            // `as_of` moves on every read; leave it out of the comparison.
            let text = String::from_utf8_lossy(&o.stdout).into_owned();
            parse(&text).map(|e| {
                let stable = match serde_json::from_str::<serde_json::Value>(text.trim()) {
                    Ok(mut v) => {
                        if let Some(o) = v.as_object_mut() {
                            o.remove("as_of");
                        }
                        v.to_string()
                    }
                    Err(_) => text.clone(),
                };
                (stable, e)
            })
        }
    };
    publish(result);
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

pub fn version() -> u64 {
    state().read().unwrap().version
}

/// Why Noon's tasks are missing, when it is something to fix.
pub fn error() -> Option<String> {
    state().read().unwrap().error.clone()
}

fn same_folder(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim_end_matches('/'), b.trim_end_matches('/'));
    !a.is_empty() && (a == b || a.starts_with(&format!("{b}/")))
}

/// The task whose workspace holds `cwd`, with the path of the project it
/// belongs to (the repository the person opened in Noon, not the workspace).
pub fn for_workspace(cwd: &str) -> Option<(NoonRef, Option<String>)> {
    let s = state().read().unwrap();
    let t = s.tasks.iter().find(|t| same_folder(cwd, &t.workspace))?;
    let path = s.projects.iter().find(|p| p.id == t.project).map(|p| p.path.clone());
    Some((t.to_ref(), path))
}

pub fn is_noon(id: &str) -> bool {
    id.starts_with(ID_PREFIX)
}

fn provider_of(name: &str) -> Option<Provider> {
    let n = name.to_lowercase();
    if n.contains("claude") {
        Some(Provider::Claude)
    } else if n.contains("codex") {
        Some(Provider::Codex)
    } else if n.contains("gemini") {
        Some(Provider::Gemini)
    } else {
        None
    }
}

fn session_of(t: &Task, project: String) -> Option<AgentSession> {
    let provider = provider_of(&t.provider)?;
    let status = if t.live {
        AgentStatus::Running
    } else if t.failed {
        AgentStatus::Failed
    } else {
        AgentStatus::Succeeded
    };
    let ended_at = if t.live { None } else { Some(t.ended_at.unwrap_or(t.created_at)) };
    let files: Vec<String> = t.last_touch.iter().map(|l| format!("{}/{}", t.workspace.trim_end_matches('/'), l.path)).collect();
    Some(AgentSession {
        id: format!("{ID_PREFIX}{}", t.session),
        provider,
        project,
        cwd: t.workspace.clone(),
        prompt: if t.instructions.trim().is_empty() { t.title.clone() } else { t.instructions.clone() },
        status,
        mode: None,
        resumed_from: None,
        source: Source::Terminal,
        // Noon owns the conversation; DevDeck offers no way to continue it.
        provider_session_id: None,
        model: None,
        started_at: t.created_at,
        ended_at,
        exit_code: None,
        result: None,
        error: None,
        usage: Usage::default(),
        nodes: vec![AgentNode {
            id: "root".into(),
            parent_id: None,
            name: provider.label().into(),
            kind: NodeKind::Root,
            status: if t.live { NodeStatus::Running } else if t.failed { NodeStatus::Failed } else { NodeStatus::Done },
            task: None,
            started_at: t.created_at,
            ended_at,
            activity: None,
            tool_calls: 0,
            files,
            model: None,
        }],
        tool_calls: vec![],
        messages: vec![],
        ext: RunExt { noon: Some(t.to_ref()), ..Default::default() },
    })
}

/// Tasks no transcript covers, as sessions of their own. `covered` holds the
/// working folders the terminal importer already shows; `project_for` files a
/// repository path under a DevDeck project.
pub fn sessions(covered: &HashSet<String>, project_for: &dyn Fn(&str) -> String) -> Vec<AgentSession> {
    let s = state().read().unwrap();
    let cutoff = now_ms() - MAX_AGE_MS;
    s.tasks
        .iter()
        .filter(|t| !t.archived && (t.live || t.created_at >= cutoff))
        .filter(|t| !covered.iter().any(|cwd| same_folder(cwd, &t.workspace)))
        .filter_map(|t| {
            let path = s.projects.iter().find(|p| p.id == t.project).map(|p| p.path.as_str()).unwrap_or(&t.workspace);
            session_of(t, project_for(path))
        })
        .collect()
}

/// Bring Noon to the front. It has no link to a single task, so this is as
/// far as a hand-off can go.
pub fn open_app() -> Result<(), String> {
    let status = Command::new("open").args(["-b", BUNDLE_ID]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(_) => Err("Noon is not installed on this Mac".into()),
        Err(e) => Err(format!("Could not open Noon: {e}")),
    }
}

/// What Noon reports is one global; tests that set it take this first.
#[cfg(test)]
pub static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Replace what Noon reports, for tests.
#[cfg(test)]
pub fn set_for_test(json: &str) {
    publish(parse(json).map(|e| (json.to_string(), e)));
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXPORT: &str = r#"{"schema":1,"build":"t","as_of":5,
      "projects":[{"id":"p1","name":"galleries","path":"/dev/galleries"}],
      "tasks":[
        {"session":"a","project":"p1","name":"Agent 1","title":"Fix the parser","instructions":"Fix the parser\nand tests",
         "provider":"Claude Code","workspace":"/ws/a","branch":"atlas/a","state":"waiting for input","needs":"approval",
         "live":true,"archived":false,"created_at":9000000000000,"failed":false,"resumes":0,
         "files":{"added":1,"modified":2,"deleted":0},"last_touch":{"path":"src/x.rs","kind":"edit","at":1}},
        {"session":"b","project":"p1","title":"Codex task","instructions":"Codex task","provider":"Codex","workspace":"/ws/b",
         "branch":"atlas/b","state":"ended","live":false,"archived":false,"created_at":9000000000000,"ended_at":9000000000500,"failed":true,"resumes":0},
        {"session":"c","project":"p1","title":"Shell","instructions":"Shell","provider":"Terminal","workspace":"/ws/c",
         "branch":"atlas/c","state":"working","live":true,"archived":false,"created_at":9000000000000,"failed":false,"resumes":0}
      ]}"#;

    #[test]
    fn a_workspace_finds_its_task_and_project() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_for_test(EXPORT);
        let (r, path) = for_workspace("/ws/a/src").expect("a folder inside the workspace");
        assert_eq!((r.session.as_str(), r.needs.as_deref(), r.files_changed), ("a", Some("approval"), Some(3)));
        assert_eq!(path.as_deref(), Some("/dev/galleries"));
        assert!(for_workspace("/ws/ab").is_none(), "a sibling folder is not the workspace");
        assert!(for_workspace("").is_none());
    }

    #[test]
    fn tasks_without_a_transcript_become_sessions() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_for_test(EXPORT);
        let covered: HashSet<String> = ["/ws/a".to_string()].into();
        let got = sessions(&covered, &|path| format!("project-of:{path}"));
        // "a" has a transcript; "c" runs a provider DevDeck has no name for.
        assert_eq!(got.len(), 1);
        let b = &got[0];
        assert_eq!((b.id.as_str(), b.provider, b.status), ("noon-b", Provider::Codex, AgentStatus::Failed));
        assert_eq!(b.project, "project-of:/dev/galleries");
        assert_eq!(b.source, Source::Terminal);
        assert!(b.provider_session_id.is_none(), "DevDeck must not offer to continue Noon's conversation");
        assert_eq!(b.ext.noon.as_ref().map(|n| n.state.as_str()), Some("ended"));
    }

    #[test]
    fn an_unknown_schema_is_refused() {
        let err = parse(r#"{"schema":2,"projects":[],"tasks":[]}"#).unwrap_err();
        assert!(err.contains("version 2"), "{err}");
        assert!(parse("not json").is_err());
    }
}
