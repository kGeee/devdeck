//! Git reads and writes, all through `git` subprocesses with argv arrays.
//! Paths always go after `--` so a filename can never be read as a flag.

use std::path::Path;
use std::time::Duration;

use crate::exec::{run, run_text, RunOpts, RunResult};
use crate::scan::ProjectInfo;

#[derive(Debug, Clone, Default)]
pub struct RepoInfo {
    pub is_repo: bool,
    pub root: Option<String>,
    pub git_dir: Option<String>,
    pub common_dir: Option<String>,
    pub is_worktree: bool,
    /// Remote name → fetch URL.
    pub remotes: Vec<(String, String)>,
}

impl RepoInfo {
    pub fn remote(&self, name: &str) -> Option<&str> {
        self.remotes.iter().find(|(n, _)| n == name).map(|(_, u)| u.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileState {
    Modified,
    Added,
    Deleted,
    Renamed,
    Copied,
    Typechange,
    Untracked,
    Conflicted,
}

impl FileState {
    pub fn letter(self) -> &'static str {
        match self {
            Self::Modified => "M",
            Self::Added => "A",
            Self::Deleted => "D",
            Self::Renamed => "R",
            Self::Copied => "C",
            Self::Typechange => "T",
            Self::Untracked => "U",
            Self::Conflicted => "!",
        }
    }
}

#[derive(Debug, Clone)]
pub struct FileChange {
    pub path: String,
    pub orig_path: Option<String>,
    pub staged: bool,
    pub unstaged: bool,
    pub untracked: bool,
    /// An entirely-untracked directory, which git collapses into one entry.
    pub is_directory: bool,
    pub state: FileState,
}

#[derive(Debug, Clone, Default)]
pub struct GitStatus {
    pub branch: Option<String>,
    pub detached: bool,
    pub unborn: bool,
    pub head: Option<String>,
    pub upstream: Option<String>,
    /// None when there is no upstream — meaningfully different from 0.
    pub ahead: Option<u32>,
    pub behind: Option<u32>,
    pub files: Vec<FileChange>,
}

#[derive(Debug, Clone)]
pub struct Commit {
    pub hash: String,
    pub short: String,
    pub subject: String,
    pub author: String,
    pub date: String,
    pub relative: String,
}

#[derive(Debug, Clone)]
pub struct Branch {
    pub name: String,
    pub sha: String,
    pub upstream: Option<String>,
    pub current: bool,
    pub remote: bool,
    pub date: Option<String>,
    pub subject: String,
}

#[derive(Debug, Clone, Default)]
pub struct GitOverview {
    pub is_repo: bool,
    pub is_worktree: bool,
    pub status: Option<GitStatus>,
    pub stashes: usize,
    /// Epoch ms of the last fetch, or None when never fetched — in which case
    /// ahead/behind are stale and must not be presented as live.
    pub fetched_at: Option<i64>,
    pub commits: Vec<Commit>,
}

#[derive(Debug, Clone, Default)]
pub struct GitSummary {
    pub name: String,
    pub is_repo: bool,
    pub branch: Option<String>,
    pub detached: bool,
    pub unborn: bool,
    pub dirty: usize,
    pub ahead: Option<u32>,
    pub behind: Option<u32>,
}

/* ── Repo identity ─────────────────────────────────────────────────────── */

fn resolve_git_path(dir: &Path, p: &str) -> String {
    let pp = Path::new(p);
    if pp.is_absolute() {
        p.to_string()
    } else {
        crate::util::normalize(&dir.join(pp)).to_string_lossy().to_string()
    }
}

pub fn repo_info(dir: &Path) -> RepoInfo {
    let Some(git_dir) = run_text("git", &["rev-parse", "--git-dir"], dir) else {
        return RepoInfo::default();
    };
    let root = run_text("git", &["rev-parse", "--show-toplevel"], dir);
    let common = run_text("git", &["rev-parse", "--git-common-dir"], dir);
    let remote_out = run_text("git", &["remote", "-v"], dir).unwrap_or_default();

    let mut remotes = Vec::new();
    for line in remote_out.lines() {
        // "origin\thttps://github.com/o/r.git (fetch)"
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() == 3 && parts[2] == "(fetch)" {
            remotes.push((parts[0].to_string(), parts[1].to_string()));
        }
    }

    RepoInfo {
        is_repo: true,
        root: Some(root.unwrap_or_else(|| dir.to_string_lossy().to_string())),
        is_worktree: Path::new(&git_dir).is_absolute() && git_dir.contains("worktrees"),
        git_dir: Some(resolve_git_path(dir, &git_dir)),
        common_dir: common.map(|c| resolve_git_path(dir, &c)),
        remotes,
    }
}

/// Age of the last fetch. A linked worktree keeps FETCH_HEAD in the common dir.
pub fn fetched_at(info: &RepoInfo) -> Option<i64> {
    for base in [&info.git_dir, &info.common_dir].into_iter().flatten() {
        if let Ok(m) = std::fs::metadata(Path::new(base).join("FETCH_HEAD")) {
            if let Ok(t) = m.modified() {
                if let Ok(d) = t.duration_since(std::time::UNIX_EPOCH) {
                    return Some(d.as_millis() as i64);
                }
            }
        }
    }
    None
}

/* ── Porcelain v2 ──────────────────────────────────────────────────────── */

/// The path field after skipping `n` space-delimited fields. Paths may
/// contain spaces, so the remainder is the path.
fn path_after(rec: &str, n: usize) -> String {
    let mut idx = 0usize;
    for _ in 0..n {
        match rec[idx..].find(' ') {
            Some(i) => idx += i + 1,
            None => return String::new(),
        }
    }
    rec[idx..].to_string()
}

fn file_state(x: char, y: char, untracked: bool) -> FileState {
    if untracked {
        return FileState::Untracked;
    }
    if x == 'U' || y == 'U' {
        return FileState::Conflicted;
    }
    let c = if x != '.' { x } else { y };
    match c {
        'A' => FileState::Added,
        'D' => FileState::Deleted,
        'R' => FileState::Renamed,
        'C' => FileState::Copied,
        'T' => FileState::Typechange,
        _ => FileState::Modified,
    }
}

/// `git status --porcelain=v2 --branch --renames -z`, parsed. A type-2
/// record is followed by its original path as a separate NUL field; an
/// unborn branch has no upstream or ab header, so ahead/behind stay None.
pub fn parse_porcelain_v2(raw: &str) -> GitStatus {
    let mut st = GitStatus::default();
    let records: Vec<&str> = raw.split('\0').collect();

    let apply = |h: &str, st: &mut GitStatus| {
        if let Some(oid) = h.strip_prefix("# branch.oid ") {
            st.unborn = oid == "(initial)";
            st.head = (!st.unborn).then(|| oid.to_string());
        } else if let Some(b) = h.strip_prefix("# branch.head ") {
            if b == "(detached)" {
                st.detached = true;
            } else {
                st.branch = Some(b.to_string());
            }
        } else if let Some(u) = h.strip_prefix("# branch.upstream ") {
            st.upstream = Some(u.to_string());
        } else if let Some(ab) = h.strip_prefix("# branch.ab ") {
            let mut it = ab.split_whitespace();
            if let (Some(a), Some(b)) = (it.next(), it.next()) {
                st.ahead = a.trim_start_matches('+').parse().ok();
                st.behind = b.trim_start_matches('-').parse().ok();
            }
        }
    };

    let mut i = 0;
    while i < records.len() {
        let rec = records[i];
        i += 1;
        if rec.is_empty() {
            continue;
        }
        let kind = rec.as_bytes()[0];
        match kind {
            b'#' => {
                for line in rec.split('\n') {
                    if line.starts_with("# ") {
                        apply(line, &mut st);
                    }
                }
            }
            b'1' | b'2' => {
                let xy: Vec<char> = rec.chars().skip(2).take(2).collect();
                let (x, y) = (xy.first().copied().unwrap_or('.'), xy.get(1).copied().unwrap_or('.'));
                let path = path_after(rec, if kind == b'1' { 8 } else { 9 });
                let orig = if kind == b'2' {
                    let o = records.get(i).map(|s| s.to_string());
                    i += 1;
                    o
                } else {
                    None
                };
                st.files.push(FileChange {
                    path,
                    orig_path: orig,
                    staged: x != '.',
                    unstaged: y != '.',
                    untracked: false,
                    is_directory: false,
                    state: file_state(x, y, false),
                });
            }
            b'u' => st.files.push(FileChange {
                path: path_after(rec, 10),
                orig_path: None,
                staged: false,
                unstaged: true,
                untracked: false,
                is_directory: false,
                state: FileState::Conflicted,
            }),
            b'?' => {
                let p = rec[2..].to_string();
                st.files.push(FileChange {
                    is_directory: p.ends_with('/'),
                    path: p,
                    orig_path: None,
                    staged: false,
                    unstaged: true,
                    untracked: true,
                    state: FileState::Untracked,
                });
            }
            _ => {}
        }
    }
    st.files.sort_by(|a, b| a.path.cmp(&b.path));
    st
}

pub fn status(dir: &Path) -> Option<GitStatus> {
    let r = run(
        "git",
        &["status", "--porcelain=v2", "--branch", "--renames", "-z"],
        dir,
        RunOpts::default(),
    );
    r.ok.then(|| parse_porcelain_v2(&r.stdout))
}

/* ── Reads ─────────────────────────────────────────────────────────────── */

pub fn log(dir: &Path, limit: usize) -> Vec<Commit> {
    // Not -z: commits are newline-separated, fields NUL-separated.
    let fmt = "--format=%H%x00%h%x00%s%x00%an%x00%aI%x00%ar";
    let n = limit.to_string();
    let r = run("git", &["log", fmt, "-n", &n], dir, RunOpts::default());
    if !r.ok {
        return vec![]; // unborn branch: expected
    }
    r.stdout
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\0').collect();
            (f.len() >= 6).then(|| Commit {
                hash: f[0].into(),
                short: f[1].into(),
                subject: f[2].into(),
                author: f[3].into(),
                date: f[4].into(),
                relative: f[5].into(),
            })
        })
        .collect()
}

pub fn branches(dir: &Path) -> Vec<Branch> {
    let fmt = "--format=%(refname)%00%(objectname:short)%00%(upstream:short)%00%(HEAD)%00%(committerdate:iso8601)%00%(contents:subject)";
    let r = run("git", &["for-each-ref", fmt, "refs/heads", "refs/remotes"], dir, RunOpts::default());
    if !r.ok {
        return vec![];
    }
    let mut out: Vec<Branch> = r
        .stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\0').collect();
            if f.len() < 6 || f[0] == "refs/remotes/origin/HEAD" || f[0].ends_with("/HEAD") {
                return None;
            }
            let remote = f[0].starts_with("refs/remotes/");
            let name = f[0].trim_start_matches("refs/heads/").trim_start_matches("refs/remotes/");
            Some(Branch {
                name: name.into(),
                sha: f[1].into(),
                upstream: (!f[2].is_empty()).then(|| f[2].to_string()),
                current: f[3] == "*",
                remote,
                date: (!f[4].is_empty()).then(|| f[4].to_string()),
                subject: f[5].into(),
            })
        })
        .collect();
    out.sort_by(|a, b| {
        b.current
            .cmp(&a.current)
            .then(a.remote.cmp(&b.remote))
            .then(b.date.clone().unwrap_or_default().cmp(&a.date.clone().unwrap_or_default()))
    });
    out
}

/// Unified diff for one path. Untracked files are diffed against /dev/null.
pub fn diff(dir: &Path, file: &str, staged: bool, untracked: bool) -> String {
    let r = if untracked {
        run("git", &["diff", "--no-color", "--no-index", "--", "/dev/null", file], dir, RunOpts::default())
    } else if staged {
        run("git", &["diff", "--no-color", "--cached", "--", file], dir, RunOpts::default())
    } else {
        run("git", &["diff", "--no-color", "--", file], dir, RunOpts::default())
    };
    r.stdout
}

pub fn stash_count(dir: &Path) -> usize {
    let r = run("git", &["stash", "list"], dir, RunOpts::default());
    if !r.ok {
        return 0;
    }
    r.stdout.lines().filter(|l| !l.trim().is_empty()).count()
}

pub fn overview(dir: &Path) -> GitOverview {
    let info = repo_info(dir);
    if !info.is_repo {
        return GitOverview::default();
    }
    GitOverview {
        is_repo: true,
        is_worktree: info.is_worktree,
        status: status(dir),
        stashes: stash_count(dir),
        fetched_at: fetched_at(&info),
        commits: log(dir, 20),
    }
}

pub fn summary(p: &ProjectInfo) -> GitSummary {
    let dir = Path::new(&p.path);
    let info = repo_info(dir);
    if !info.is_repo {
        return GitSummary { name: p.name.clone(), ..Default::default() };
    }
    let st = status(dir).unwrap_or_default();
    GitSummary {
        name: p.name.clone(),
        is_repo: true,
        branch: st.branch.clone(),
        detached: st.detached,
        unborn: st.unborn,
        dirty: st.files.len(),
        ahead: st.ahead,
        behind: st.behind,
    }
}

/// One summary per project, at most 4 git processes at a time.
pub fn summaries(projects: &[ProjectInfo]) -> Vec<GitSummary> {
    let queue = std::sync::Mutex::new(projects.iter().cloned().enumerate().collect::<Vec<_>>());
    let results = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| loop {
                let next = queue.lock().unwrap().pop();
                let Some((i, p)) = next else { break };
                let sum = summary(&p);
                results.lock().unwrap().push((i, sum));
            });
        }
    });
    let mut r = results.into_inner().unwrap();
    r.sort_by_key(|(i, _)| *i);
    r.into_iter().map(|(_, s)| s).collect()
}

/* ── Writes ────────────────────────────────────────────────────────────── */

fn with_paths<'a>(head: &[&'a str], paths: &'a [String]) -> Vec<&'a str> {
    let mut v: Vec<&str> = head.to_vec();
    v.push("--");
    v.extend(paths.iter().map(|s| s.as_str()));
    v
}

pub fn stage(dir: &Path, paths: &[String]) -> RunResult {
    run("git", &with_paths(&["add"], paths), dir, RunOpts::default())
}

pub fn unstage(dir: &Path, paths: &[String]) -> RunResult {
    run("git", &with_paths(&["restore", "--staged"], paths), dir, RunOpts::default())
}

/// Discard working-tree changes. Untracked paths have nothing to restore and
/// are removed instead; the split is decided from live status, not the caller.
pub fn discard(dir: &Path, paths: &[String]) -> RunResult {
    let st = status(dir).unwrap_or_default();
    let untracked_set: std::collections::HashSet<&str> =
        st.files.iter().filter(|f| f.untracked).map(|f| f.path.as_str()).collect();
    let (untracked, tracked): (Vec<String>, Vec<String>) =
        paths.iter().cloned().partition(|p| untracked_set.contains(p.as_str()));
    if !tracked.is_empty() {
        let r = run("git", &with_paths(&["restore", "--worktree"], &tracked), dir, RunOpts::default());
        if !r.ok {
            return r;
        }
    }
    if !untracked.is_empty() {
        return run("git", &with_paths(&["clean", "-fd"], &untracked), dir, RunOpts::default());
    }
    RunResult { ok: true, ..Default::default() }
}

/// The message goes over stdin via `-F -`, never as an argv element.
pub fn commit(dir: &Path, message: &str, amend: bool) -> Result<String, String> {
    let message = message.trim();
    if message.is_empty() {
        return Err("A commit message is required".into());
    }
    let st = status(dir).unwrap_or_default();
    if st.files.iter().any(|f| f.state == FileState::Conflicted) {
        return Err("Resolve the merge conflicts before committing".into());
    }
    if !amend && !st.files.iter().any(|f| f.staged) {
        return Err("Nothing staged to commit".into());
    }
    let mut args = vec!["commit", "-F", "-"];
    if amend {
        args.push("--amend");
    }
    let r = run("git", &args, dir, RunOpts { input: Some(message), ..Default::default() });
    if r.ok {
        Ok(r.stdout.trim().to_string())
    } else {
        Err(r.err_text("Commit failed"))
    }
}

/// Branch names git would reject anyway; a clear message beats a raw error.
pub fn validate_branch(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("branch is required".into());
    }
    if name.starts_with('-') || name.chars().any(|c| c.is_whitespace() || "~^:?*[\\".contains(c)) {
        return Err("Branch name contains characters git does not allow".into());
    }
    Ok(())
}

pub fn create_branch(dir: &Path, name: &str) -> Result<(), String> {
    validate_branch(name)?;
    let r = run("git", &["switch", "-c", name], dir, RunOpts::default());
    r.ok.then_some(()).ok_or_else(|| r.err_text("Branch operation failed"))
}

pub fn switch_branch(dir: &Path, name: &str) -> Result<(), String> {
    validate_branch(name)?;
    let r = run("git", &["switch", name], dir, RunOpts::default());
    r.ok.then_some(()).ok_or_else(|| r.err_text("Branch operation failed"))
}

/// Argv for a sync action, validated against current state.
pub fn sync_args(dir: &Path, action: &str) -> Result<Vec<String>, String> {
    let st = status(dir).ok_or("Not a git repository")?;
    let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect();
    match action {
        "fetch" => Ok(v(&["fetch", "--all", "--prune"])),
        // ff-only: never create a surprise merge commit from a button press.
        "pull" => Ok(v(&["pull", "--ff-only"])),
        "push" => {
            if st.detached {
                return Err("Cannot push from a detached HEAD".into());
            }
            if st.unborn {
                return Err("Nothing to push — this branch has no commits yet".into());
            }
            if st.upstream.is_some() {
                Ok(v(&["push"]))
            } else {
                let b = st.branch.unwrap_or_default();
                Ok(vec!["push".into(), "--set-upstream".into(), "origin".into(), b])
            }
        }
        _ => Err("action must be fetch, pull or push".into()),
    }
}

pub const NETWORK_TIMEOUT: Duration = Duration::from_secs(120);

/* ── Worktrees, branch diffs and merges ────────────────────────────────── */

#[derive(Debug, Clone, PartialEq)]
pub struct WorktreeEntry {
    pub path: String,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub detached: bool,
    pub locked: bool,
    pub prunable: bool,
}

/// `git worktree list --porcelain`: one attribute per line, records
/// separated by a blank line, each starting with `worktree <path>`.
pub fn parse_worktree_list(raw: &str) -> Vec<WorktreeEntry> {
    let mut out = Vec::new();
    let mut cur: Option<WorktreeEntry> = None;
    for line in raw.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            out.extend(cur.take());
            cur = Some(WorktreeEntry { path: p.to_string(), head: None, branch: None, detached: false, locked: false, prunable: false });
            continue;
        }
        let Some(e) = cur.as_mut() else { continue };
        if let Some(h) = line.strip_prefix("HEAD ") {
            e.head = Some(h.to_string());
        } else if let Some(b) = line.strip_prefix("branch ") {
            e.branch = Some(b.trim_start_matches("refs/heads/").to_string());
        } else if line == "detached" {
            e.detached = true;
        } else if line.starts_with("locked") {
            e.locked = true;
        } else if line.starts_with("prunable") {
            e.prunable = true;
        }
    }
    out.extend(cur);
    out
}

pub fn worktrees(repo: &Path) -> Vec<WorktreeEntry> {
    let r = run("git", &["worktree", "list", "--porcelain"], repo, RunOpts::default());
    if !r.ok {
        return vec![];
    }
    parse_worktree_list(&r.stdout)
}

/// Full commit id for a revision, or None when it does not resolve.
pub fn rev_parse(dir: &Path, rev: &str) -> Option<String> {
    if rev.starts_with('-') {
        return None;
    }
    let spec = format!("{rev}^{{commit}}");
    run_text("git", &["rev-parse", "--verify", "--quiet", &spec], dir).filter(|s| !s.is_empty())
}

/// Create a linked worktree at `path` (absolute) on a new branch forked from
/// `base`. Nothing in the main checkout changes.
pub fn worktree_add(repo: &Path, path: &Path, branch: &str, base: &str) -> Result<(), String> {
    validate_branch(branch)?;
    if !path.is_absolute() {
        return Err("Worktree path must be absolute".into());
    }
    if base.starts_with('-') {
        return Err("Invalid base revision".into());
    }
    let p = path.to_string_lossy().to_string();
    let r = run("git", &["worktree", "add", "-b", branch, p.as_str(), base], repo, RunOpts { timeout: Duration::from_secs(120), input: None });
    r.ok.then_some(()).ok_or_else(|| r.err_text("Could not create the worktree"))
}

/// Remove a linked worktree. `force` also discards its uncommitted and
/// untracked files. Stale bookkeeping is pruned either way.
pub fn worktree_remove(repo: &Path, path: &Path, force: bool) -> Result<(), String> {
    let p = path.to_string_lossy().to_string();
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(p.as_str());
    let r = run("git", &args, repo, RunOpts { timeout: Duration::from_secs(60), input: None });
    let _ = run("git", &["worktree", "prune"], repo, RunOpts::default());
    r.ok.then_some(()).ok_or_else(|| r.err_text("Could not remove the worktree"))
}

pub fn delete_branch(repo: &Path, name: &str, force: bool) -> Result<(), String> {
    validate_branch(name)?;
    let r = run("git", &["branch", if force { "-D" } else { "-d" }, name], repo, RunOpts::default());
    r.ok.then_some(()).ok_or_else(|| r.err_text("Could not delete the branch"))
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DiffFile {
    pub path: String,
    /// None for binary files and untracked files.
    pub added: Option<u32>,
    pub removed: Option<u32>,
    pub untracked: bool,
}

#[derive(Debug, Clone, Default)]
pub struct DiffSummary {
    pub files: Vec<DiffFile>,
    pub added: u32,
    pub removed: u32,
    /// Commits on HEAD since the base.
    pub commits: usize,
    /// Uncommitted or untracked work in the working tree.
    pub uncommitted: bool,
}

/// `git diff --numstat -z --no-renames`: `added\tremoved\tpath` records,
/// NUL-terminated; `-` counts mark binary files.
pub fn parse_numstat_z(raw: &str) -> Vec<DiffFile> {
    raw.split('\0')
        .filter(|r| !r.trim().is_empty())
        .filter_map(|rec| {
            let mut it = rec.trim_start_matches('\n').splitn(3, '\t');
            let (a, d, p) = (it.next()?, it.next()?, it.next()?);
            Some(DiffFile { path: p.to_string(), added: a.parse().ok(), removed: d.parse().ok(), untracked: false })
        })
        .collect()
}

/// Everything a working tree changed since `base`: commits made on top of
/// it, plus uncommitted and untracked work. Shell-made edits show up here
/// even though no tool call ever named them.
pub fn diff_summary(dir: &Path, base: &str) -> Option<DiffSummary> {
    if base.starts_with('-') {
        return None;
    }
    let r = run("git", &["diff", "--numstat", "-z", "--no-renames", base], dir, RunOpts::default());
    if !r.ok {
        return None;
    }
    let mut s = DiffSummary { files: parse_numstat_z(&r.stdout), ..Default::default() };
    let u = run("git", &["ls-files", "--others", "--exclude-standard", "-z"], dir, RunOpts::default());
    if u.ok {
        for p in u.stdout.split('\0').filter(|p| !p.is_empty()) {
            s.files.push(DiffFile { path: p.to_string(), added: None, removed: None, untracked: true });
        }
    }
    s.added = s.files.iter().filter_map(|f| f.added).sum();
    s.removed = s.files.iter().filter_map(|f| f.removed).sum();
    s.files.sort_by(|a, b| a.path.cmp(&b.path));
    let range = format!("{base}..HEAD");
    s.commits = run_text("git", &["rev-list", "--count", &range], dir).and_then(|c| c.parse().ok()).unwrap_or(0);
    s.uncommitted = status(dir).map(|st| !st.files.is_empty()).unwrap_or(false);
    Some(s)
}

/// Diff of one file in a working tree against `base` (commits plus
/// uncommitted edits). Untracked files are diffed against /dev/null.
pub fn diff_against(dir: &Path, base: &str, file: &str, untracked: bool) -> String {
    if untracked {
        return diff(dir, file, false, true);
    }
    if base.starts_with('-') {
        return String::new();
    }
    run("git", &["diff", "--no-color", base, "--", file], dir, RunOpts::default()).stdout
}

/// Stage everything (respecting .gitignore) and commit it. Ok(false) when
/// the tree was already clean.
pub fn commit_all(dir: &Path, message: &str) -> Result<bool, String> {
    let st = status(dir).ok_or("Not a git repository")?;
    if st.files.is_empty() {
        return Ok(false);
    }
    let r = run("git", &["add", "-A"], dir, RunOpts { timeout: Duration::from_secs(60), input: None });
    if !r.ok {
        return Err(r.err_text("Could not stage the changes"));
    }
    commit(dir, message, false).map(|_| true)
}

#[derive(Debug, Clone, PartialEq)]
pub enum MergeCheck {
    Clean,
    Conflicts(Vec<String>),
    /// git too old for `merge-tree --write-tree` (before 2.38), or it failed.
    Unknown,
}

/// Would merging `branch` into HEAD conflict? `merge-tree --write-tree`
/// computes the merge in the object store only: the index and working tree
/// are never touched.
pub fn merge_check(repo: &Path, branch: &str) -> MergeCheck {
    if validate_branch(branch).is_err() {
        return MergeCheck::Unknown;
    }
    let r = run("git", &["merge-tree", "--write-tree", "--name-only", "--no-messages", "HEAD", branch], repo, RunOpts::default());
    match r.code {
        Some(0) => MergeCheck::Clean,
        // First line is the tree id, then one conflicted path per line.
        Some(1) => MergeCheck::Conflicts(r.stdout.lines().skip(1).take_while(|l| !l.is_empty()).map(String::from).collect()),
        _ => MergeCheck::Unknown,
    }
}

/// Merge `branch` into the branch checked out in `repo`, always with a merge
/// commit so the run's work stays one revertable unit. Refuses on a detached
/// HEAD, on uncommitted tracked changes, and on a predicted conflict; if git
/// still stops mid-merge, the merge is aborted so the checkout is left as
/// it was. The message is a single argv element after `-m`, never a shell.
pub fn merge_branch(repo: &Path, branch: &str, message: &str) -> Result<String, String> {
    validate_branch(branch)?;
    let st = status(repo).ok_or("Not a git repository")?;
    let Some(current) = st.branch.clone().filter(|_| !st.detached) else {
        return Err("The project checkout is on a detached HEAD. Switch to a branch first.".into());
    };
    if st.files.iter().any(|f| !f.untracked) {
        return Err(format!("{current} has uncommitted changes in the project checkout. Commit or stash them first."));
    }
    if let MergeCheck::Conflicts(files) = merge_check(repo, branch) {
        let shown: Vec<&str> = files.iter().take(8).map(|s| s.as_str()).collect();
        let more = if files.len() > 8 { format!(" and {} more", files.len() - 8) } else { String::new() };
        return Err(format!("Merging {branch} into {current} would conflict in {}{more}. Nothing was changed.", shown.join(", ")));
    }
    let r = run("git", &["merge", "--no-ff", "-m", message, branch], repo, RunOpts { timeout: Duration::from_secs(120), input: None });
    if !r.ok {
        let _ = run("git", &["merge", "--abort"], repo, RunOpts::default());
        return Err(r.err_text("Merge failed"));
    }
    Ok(format!("Merged {branch} into {current}"))
}

/// Push a branch to origin and set it as upstream.
pub fn push_branch(dir: &Path, branch: &str) -> Result<(), String> {
    validate_branch(branch)?;
    let r = run("git", &["push", "--set-upstream", "origin", branch], dir, RunOpts { timeout: NETWORK_TIMEOUT, input: None });
    r.ok.then_some(()).ok_or_else(|| r.err_text("Push failed"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain() {
        let raw = "# branch.oid abc\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -1\0\
1 .M N... 100644 100644 100644 a b src/my file.ts\0\
2 R. N... 100644 100644 100644 a b R100 new.ts\0old.ts\0\
? untracked dir/\0";
        let s = parse_porcelain_v2(raw);
        assert_eq!(s.branch.as_deref(), Some("main"));
        assert_eq!((s.ahead, s.behind), (Some(2), Some(1)));
        assert_eq!(s.files.len(), 3);
        let renamed = s.files.iter().find(|f| f.path == "new.ts").unwrap();
        assert_eq!(renamed.orig_path.as_deref(), Some("old.ts"));
        assert!(renamed.staged);
        assert!(s.files.iter().any(|f| f.path == "src/my file.ts" && f.unstaged));
        assert!(s.files.iter().any(|f| f.is_directory));
    }

    #[test]
    fn worktree_list() {
        let raw = "worktree /p\nHEAD aaa\nbranch refs/heads/main\n\nworktree /w/1\nHEAD bbb\nbranch refs/heads/devdeck/fix-1\nlocked\n\nworktree /w/2\nHEAD ccc\ndetached\nprunable gitdir file points to non-existent location\n";
        let w = parse_worktree_list(raw);
        assert_eq!(w.len(), 3);
        assert_eq!(w[1].branch.as_deref(), Some("devdeck/fix-1"));
        assert!(w[1].locked && w[2].detached && w[2].prunable);
    }

    #[test]
    fn numstat() {
        let f = parse_numstat_z("3\t1\tsrc/a b.rs\0-\t-\timg.png\0");
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].path.as_str(), f[0].added, f[0].removed), ("src/a b.rs", Some(3), Some(1)));
        assert_eq!(f[1].added, None);
    }

    #[test]
    fn unborn() {
        let s = parse_porcelain_v2("# branch.oid (initial)\0# branch.head main\0");
        assert!(s.unborn);
        assert_eq!(s.ahead, None);
    }
}
