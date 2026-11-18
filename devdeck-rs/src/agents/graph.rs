//! Cross-project activity graph, built from recorded tool calls rather than
//! anything the models say. The interesting structure is the cross-project
//! edge: a run launched in project A that reads or writes a file under B.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::types::*;
use crate::util::rel_display;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GNodeKind {
    Project,
    Session,
    Subagent,
    File,
    Host,
}

#[derive(Debug, Clone)]
pub struct GNode {
    pub id: String,
    pub kind: GNodeKind,
    pub label: String,
    pub project: Option<String>,
    pub status: Option<String>,
    pub live: bool,
    pub weight: u32,
    /// A file that two open runs in different working trees both wrote.
    pub overlap: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GEdgeKind {
    RanIn,
    Delegated,
    Read,
    Write,
    Network,
    CrossProject,
    /// A write into a file another open run also wrote.
    Overlap,
}

#[derive(Debug, Clone)]
pub struct GEdge {
    pub id: String,
    pub source: String,
    pub target: String,
    pub kind: GEdgeKind,
    pub count: u32,
}

#[derive(Debug, Clone, Default)]
pub struct ActivityGraph {
    pub nodes: Vec<GNode>,
    pub edges: Vec<GEdge>,
    pub sessions: usize,
    pub files: usize,
    pub cross_project_links: usize,
    pub truncated_files: usize,
    pub overlaps: Vec<Overlap>,
}

/// One file written by runs that cannot see each other's edits: each is
/// live, or works in a worktree that has not been merged or discarded, and
/// they are in different working trees. Whichever merges second conflicts.
#[derive(Debug, Clone, PartialEq)]
pub struct Overlap {
    pub file: String,
    pub project: Option<String>,
    pub runs: Vec<OverlapRun>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OverlapRun {
    pub session_id: String,
    pub project: String,
    pub label: String,
    pub live: bool,
    /// The worktree's branch, or "checkout".
    pub place: String,
}

/// Where a run's edits live, if they are still unmerged and invisible to
/// other working trees: its worktree path, or the project checkout while
/// the run is live.
fn open_tree(s: &AgentSession) -> Option<String> {
    match &s.ext.worktree {
        Some(w) if Path::new(&w.path).is_dir() => Some(w.path.clone()),
        Some(_) => None,
        None if s.status.live() => Some(format!("checkout:{}", s.project)),
        None => None,
    }
}

fn find_overlaps(sessions: &[&AgentSession], projects: &[(String, String)]) -> Vec<Overlap> {
    // file → (tree, session index), first write per session.
    let mut by_file: HashMap<String, Vec<(String, usize)>> = HashMap::new();
    for (i, s) in sessions.iter().enumerate() {
        let Some(tree) = open_tree(s) else { continue };
        let mut seen = HashSet::new();
        for c in s.tool_calls.iter().filter(|c| c.effect == ToolEffect::Write) {
            if let Some(p) = &c.path {
                if seen.insert(p.clone()) {
                    by_file.entry(p.clone()).or_default().push((tree.clone(), i));
                }
            }
        }
    }
    let mut out: Vec<Overlap> = by_file
        .into_iter()
        .filter(|(_, v)| v.iter().map(|(t, _)| t).collect::<HashSet<_>>().len() > 1)
        .map(|(file, v)| {
            let mut runs: Vec<OverlapRun> = v
                .iter()
                .map(|(_, i)| {
                    let s = sessions[*i];
                    OverlapRun {
                        session_id: s.id.clone(),
                        project: s.project.clone(),
                        label: s.prompt.chars().take(80).collect(),
                        live: s.status.live(),
                        place: s.ext.worktree.as_ref().map(|w| w.branch.clone()).unwrap_or_else(|| "checkout".into()),
                    }
                })
                .collect();
            runs.sort_by(|a, b| b.live.cmp(&a.live).then(a.label.cmp(&b.label)));
            Overlap { project: owning(&file, projects).map(|o| o.0.clone()), file, runs }
        })
        .collect();
    out.sort_by(|a, b| b.runs.iter().filter(|r| r.live).count().cmp(&a.runs.iter().filter(|r| r.live).count()).then(a.file.cmp(&b.file)));
    out
}

const MAX_FILE_NODES: usize = 120;

fn owning<'a>(file: &str, projects: &'a [(String, String)]) -> Option<&'a (String, String)> {
    projects
        .iter()
        .filter(|(_, path)| file == path || file.starts_with(&format!("{}/", path.trim_end_matches('/'))))
        .max_by_key(|(_, path)| path.len())
}

/// A path inside a run's worktree, mapped to the same path in the project's
/// checkout, so the same file edited from two worktrees is one node (and an
/// overlap between parallel runs is visible) and is owned by the project.
fn canonical(path: &str, w: &WorktreeRef) -> String {
    let root = w.path.trim_end_matches('/');
    if path == root {
        return w.project_path.clone();
    }
    match path.strip_prefix(&format!("{root}/")) {
        Some(rest) => format!("{}/{rest}", w.project_path.trim_end_matches('/')),
        None => path.to_string(),
    }
}

/// Files a worktree changed according to git, as project paths. This is the
/// only record of edits made by shell commands (sed, formatters, codegen),
/// which never name a path in a tool call. Cached briefly per worktree: the
/// graph rebuilds every few seconds and each lookup is four git processes.
fn worktree_writes(w: &WorktreeRef) -> Vec<String> {
    type Cache = Mutex<HashMap<String, (Instant, Vec<String>)>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some((at, files)) = cache.lock().unwrap().get(&w.path) {
        if at.elapsed() < Duration::from_secs(20) {
            return files.clone();
        }
    }
    let files: Vec<String> = if Path::new(&w.path).is_dir() {
        crate::git::diff_summary(Path::new(&w.path), &w.base_sha)
            .map(|d| d.files.into_iter().map(|f| format!("{}/{}", w.project_path.trim_end_matches('/'), f.path)).collect())
            .unwrap_or_default()
    } else {
        vec![]
    };
    cache.lock().unwrap().insert(w.path.clone(), (Instant::now(), files.clone()));
    files
}

/// A worktree run with its paths mapped onto the project and a write for
/// every file git says changed that no tool call recorded.
fn with_worktree_writes(s: &AgentSession) -> Cow<'_, AgentSession> {
    let Some(w) = &s.ext.worktree else { return Cow::Borrowed(s) };
    let mut out = s.clone();
    for c in out.tool_calls.iter_mut() {
        if let Some(p) = &c.path {
            c.path = Some(canonical(p, w));
        }
    }
    for n in out.nodes.iter_mut() {
        for f in n.files.iter_mut() {
            *f = canonical(f, w);
        }
    }
    let recorded: HashSet<String> = out.tool_calls.iter().filter(|c| c.effect == ToolEffect::Write).filter_map(|c| c.path.clone()).collect();
    let at = s.ended_at.unwrap_or(s.started_at);
    for f in worktree_writes(w) {
        if recorded.contains(&f) {
            continue;
        }
        out.tool_calls.push(ToolCall {
            id: format!("git-diff:{f}"),
            node_id: "root".into(),
            name: "git diff".into(),
            effect: ToolEffect::Write,
            summary: f.clone(),
            started_at: at,
            ended_at: Some(at),
            status: ToolStatus::Ok,
            result: None,
            path: Some(f),
            host: None,
        });
    }
    Cow::Owned(out)
}

pub fn build(sessions: &[AgentSession], projects: &[(String, String)]) -> ActivityGraph {
    let prepared: Vec<Cow<AgentSession>> = sessions.iter().map(with_worktree_writes).collect();
    let refs: Vec<&AgentSession> = prepared.iter().map(|c| c.as_ref()).collect();
    build_refs(&refs, projects)
}

fn build_refs(sessions: &[&AgentSession], projects: &[(String, String)]) -> ActivityGraph {
    let mut order: Vec<String> = Vec::new();
    let mut nodes: HashMap<String, GNode> = HashMap::new();
    let mut edge_order: Vec<String> = Vec::new();
    let mut edges: HashMap<String, GEdge> = HashMap::new();

    let add_node = |n: GNode, nodes: &mut HashMap<String, GNode>, order: &mut Vec<String>| {
        if let Some(e) = nodes.get_mut(&n.id) {
            e.weight += n.weight;
            if n.status.is_some() {
                e.status = n.status;
                e.live = n.live;
            }
        } else {
            order.push(n.id.clone());
            nodes.insert(n.id.clone(), n);
        }
    };
    let add_edge = |s: &str, t: &str, k: GEdgeKind, edges: &mut HashMap<String, GEdge>, eo: &mut Vec<String>| -> bool {
        let id = format!("{s}->{t}:{k:?}");
        if let Some(e) = edges.get_mut(&id) {
            e.count += 1;
            false
        } else {
            eo.push(id.clone());
            edges.insert(id.clone(), GEdge { id, source: s.into(), target: t.into(), kind: k, count: 1 });
            true
        }
    };

    // Count touches first so the cap keeps the most-touched files.
    let mut touches: HashMap<String, u32> = HashMap::new();
    for s in sessions {
        for c in &s.tool_calls {
            if let Some(p) = &c.path {
                if matches!(c.effect, ToolEffect::Read | ToolEffect::Write) {
                    *touches.entry(p.clone()).or_default() += 1;
                }
            }
        }
    }
    let mut ranked: Vec<(&String, &u32)> = touches.iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    let kept: std::collections::HashSet<&String> = ranked.iter().take(MAX_FILE_NODES).map(|(p, _)| *p).collect();
    let truncated = ranked.len().saturating_sub(kept.len());
    let mut cross = 0;
    let overlaps = find_overlaps(sessions, projects);
    let overlap_files: HashSet<&str> = overlaps.iter().map(|o| o.file.as_str()).collect();
    // Overlapping files are always drawn, however rarely touched.
    let kept: HashSet<&String> = kept.into_iter().chain(touches.keys().filter(|k| overlap_files.contains(k.as_str()))).collect();

    for s in sessions {
        let pid = format!("project:{}", s.project);
        add_node(
            GNode { id: pid.clone(), kind: GNodeKind::Project, label: s.project.clone(), project: Some(s.project.clone()), status: None, live: false, weight: 1, overlap: false },
            &mut nodes,
            &mut order,
        );
        let sid = format!("session:{}", s.id);
        add_node(
            GNode {
                id: sid.clone(),
                kind: GNodeKind::Session,
                label: s.prompt.chars().take(60).collect(),
                project: Some(s.project.clone()),
                status: Some(s.status.label().into()),
                live: s.status.live(),
                weight: 1,
                overlap: false,
            },
            &mut nodes,
            &mut order,
        );
        add_edge(&sid, &pid, GEdgeKind::RanIn, &mut edges, &mut edge_order);

        for n in s.nodes.iter().filter(|n| n.kind == NodeKind::Subagent) {
            let subid = format!("subagent:{}:{}", s.id, n.id);
            add_node(
                GNode {
                    id: subid.clone(),
                    kind: GNodeKind::Subagent,
                    label: n.name.clone(),
                    project: Some(s.project.clone()),
                    status: Some(format!("{:?}", n.status).to_lowercase()),
                    live: n.status == NodeStatus::Running,
                    weight: n.tool_calls.max(1),
                    overlap: false,
                },
                &mut nodes,
                &mut order,
            );
            add_edge(&sid, &subid, GEdgeKind::Delegated, &mut edges, &mut edge_order);
        }

        for c in &s.tool_calls {
            let actor_id = if c.node_id == "root" { sid.clone() } else { format!("subagent:{}:{}", s.id, c.node_id) };
            let actor = if nodes.contains_key(&actor_id) { actor_id } else { sid.clone() };

            if let Some(h) = &c.host {
                let hid = format!("host:{h}");
                add_node(
                    GNode { id: hid.clone(), kind: GNodeKind::Host, label: h.clone(), project: None, status: None, live: false, weight: 1, overlap: false },
                    &mut nodes,
                    &mut order,
                );
                add_edge(&actor, &hid, GEdgeKind::Network, &mut edges, &mut edge_order);
                continue;
            }
            let Some(path) = &c.path else { continue };
            if !matches!(c.effect, ToolEffect::Read | ToolEffect::Write) || !kept.contains(path) {
                continue;
            }
            let owner = owning(path, projects);
            let fid = format!("file:{path}");
            let label = match owner {
                Some((_, root)) => {
                    let r = rel_display(root, path);
                    if r == *path { crate::util::basename(path) } else { r }
                }
                None => path.clone(),
            };
            if !nodes.contains_key(&fid) {
                add_node(
                    GNode {
                        id: fid.clone(),
                        kind: GNodeKind::File,
                        label,
                        project: owner.map(|o| o.0.clone()),
                        status: None,
                        live: false,
                        weight: touches.get(path).copied().unwrap_or(1),
                        overlap: false,
                    },
                    &mut nodes,
                    &mut order,
                );
            }
            let overlap = overlap_files.contains(path.as_str());
            if overlap {
                if let Some(n) = nodes.get_mut(&fid) {
                    n.overlap = true;
                }
            }
            let kind = match c.effect {
                ToolEffect::Write if overlap => GEdgeKind::Overlap,
                ToolEffect::Write => GEdgeKind::Write,
                _ => GEdgeKind::Read,
            };
            add_edge(&actor, &fid, kind, &mut edges, &mut edge_order);

            if let Some((oname, _)) = owner {
                if *oname != s.project {
                    let oid = format!("project:{oname}");
                    add_node(
                        GNode { id: oid.clone(), kind: GNodeKind::Project, label: oname.clone(), project: Some(oname.clone()), status: None, live: false, weight: 1, overlap: false },
                        &mut nodes,
                        &mut order,
                    );
                    if add_edge(&pid, &oid, GEdgeKind::CrossProject, &mut edges, &mut edge_order) {
                        cross += 1;
                    }
                    add_edge(&fid, &oid, GEdgeKind::RanIn, &mut edges, &mut edge_order);
                }
            }
        }
    }

    ActivityGraph {
        nodes: order.iter().filter_map(|id| nodes.remove(id)).collect(),
        edges: edge_order.iter().filter_map(|id| edges.remove(id)).collect(),
        sessions: sessions.len(),
        files: kept.len(),
        cross_project_links: cross,
        truncated_files: truncated,
        overlaps,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(id: &str, status: AgentStatus, worktree: Option<WorktreeRef>, writes: &[&str]) -> AgentSession {
        AgentSession {
            id: id.into(),
            provider: Provider::Claude,
            project: "p".into(),
            cwd: "/dev/p".into(),
            prompt: id.into(),
            status,
            mode: Some(Mode::Edit),
            resumed_from: None,
            source: Source::DevDeck,
            provider_session_id: None,
            model: None,
            started_at: 0,
            ended_at: None,
            exit_code: None,
            result: None,
            error: None,
            usage: Usage::default(),
            nodes: vec![],
            tool_calls: writes
                .iter()
                .enumerate()
                .map(|(i, p)| ToolCall {
                    id: format!("{id}-{i}"),
                    node_id: "root".into(),
                    name: "Edit".into(),
                    effect: ToolEffect::Write,
                    summary: String::new(),
                    started_at: 0,
                    ended_at: None,
                    status: ToolStatus::Ok,
                    result: None,
                    path: Some(p.to_string()),
                    host: None,
                })
                .collect(),
            messages: vec![],
            ext: RunExt { worktree, ..Default::default() },
        }
    }

    #[test]
    fn overlaps_need_two_open_trees() {
        let dir = std::env::temp_dir().join(format!("devdeck-graph-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let w = WorktreeRef {
            id: "1".into(),
            project: "p".into(),
            project_path: "/dev/p".into(),
            path: dir.to_string_lossy().to_string(),
            branch: "devdeck/x-1".into(),
            base_branch: None,
            base_sha: "HEAD".into(),
            label: "x".into(),
            created_at: 0,
        };
        let in_wt = format!("{}/src/a.rs", w.path);
        let projects = vec![("p".to_string(), "/dev/p".to_string())];
        let a = session("live", AgentStatus::Running, None, &["/dev/p/src/a.rs", "/dev/p/src/b.rs"]);
        let b = session("wt", AgentStatus::Succeeded, Some(w.clone()), &[in_wt.as_str()]);
        let done = session("done", AgentStatus::Succeeded, None, &["/dev/p/src/a.rs"]);
        let g = build(&[a.clone(), b.clone(), done], &projects);
        assert_eq!(g.overlaps.len(), 1, "{:?}", g.overlaps);
        assert_eq!(g.overlaps[0].file, "/dev/p/src/a.rs");
        assert_eq!(g.overlaps[0].runs.len(), 2, "a finished checkout run is merged work, not an overlap");
        assert!(g.nodes.iter().any(|n| n.overlap && n.label.ends_with("a.rs")));
        assert!(g.edges.iter().any(|e| e.kind == GEdgeKind::Overlap));
        // Two writes from the same tree (a follow-up in the same worktree) never overlap.
        let b2 = session("wt2", AgentStatus::Running, Some(w), &[in_wt.as_str()]);
        assert!(build(&[b, b2], &projects).overlaps.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn worktree_paths_map_onto_the_project() {
        let w = WorktreeRef {
            id: "1".into(),
            project: "p".into(),
            project_path: "/dev/p".into(),
            path: "/home/.devdeck/worktrees/p/1".into(),
            branch: "devdeck/x-1".into(),
            base_branch: Some("main".into()),
            base_sha: "abc".into(),
            label: "x".into(),
            created_at: 0,
        };
        assert_eq!(canonical("/home/.devdeck/worktrees/p/1/src/a.rs", &w), "/dev/p/src/a.rs");
        assert_eq!(canonical("/home/.devdeck/worktrees/p/10/a.rs", &w), "/home/.devdeck/worktrees/p/10/a.rs");
        assert_eq!(canonical("/etc/hosts", &w), "/etc/hosts");
    }
}
