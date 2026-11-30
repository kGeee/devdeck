//! DevDeck-owned git worktrees: one per run that asks for isolation.
//!
//! Layout under the data directory:
//!
//!   worktrees/<project>/<id>/            the linked worktree
//!   worktrees/<project>/<id>.json        its WorktreeRef
//!   worktrees/<project>/<id>.setup.log   output of copying and setup
//!
//! Branches are named `devdeck/<slug>-<id>` so they are easy to recognise and
//! clean up from a plain terminal too.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::actions::load_worktree_config;
use crate::agents::types::WorktreeRef;
use crate::exec::{run, RunOpts};
use crate::git;
use crate::util::{first_line, now_ms, truncate};

pub fn root() -> PathBuf {
    crate::config::data_dir().join("worktrees")
}

fn dir_name(project: &str) -> String {
    let s: String = project
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .collect();
    if s.is_empty() || s.starts_with('.') {
        format!("_{s}")
    } else {
        s
    }
}

fn project_dir(project: &str) -> PathBuf {
    root().join(dir_name(project))
}

fn meta_path(project: &str, id: &str) -> PathBuf {
    project_dir(project).join(format!("{id}.json"))
}

pub fn setup_log_path(w: &WorktreeRef) -> PathBuf {
    project_dir(&w.project).join(format!("{}.setup.log", w.id))
}

/// Branch-safe slug from free text: lowercase ASCII words joined by dashes,
/// at most 32 characters.
pub fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if out.len() >= 32 {
            break;
        }
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let t = out.trim_end_matches('-');
    if t.is_empty() {
        "run".into()
    } else {
        t.to_string()
    }
}

fn save(w: &WorktreeRef) -> Result<(), String> {
    let json = serde_json::to_string_pretty(w).map_err(|e| e.to_string())?;
    std::fs::write(meta_path(&w.project, &w.id), json).map_err(|e| format!("Could not save worktree record: {e}"))
}

/// Make a worktree for `project`, forked from the commit its checkout is on,
/// then copy in the files and run the setup command its devdeck.json
/// declares. Blocking: setup can take minutes, so call it off the UI thread.
/// On any failure nothing is left behind except the setup log.
pub fn create(project: &str, project_path: &str, label: &str) -> Result<WorktreeRef, String> {
    let repo = Path::new(project_path);
    if !git::repo_info(repo).is_repo {
        return Err(format!("{project} is not a git repository, so a run cannot get its own worktree there."));
    }
    let st = git::status(repo).ok_or("Could not read git status")?;
    if st.unborn {
        return Err("This repository has no commits yet. Make a first commit before running in a worktree.".into());
    }
    let base_sha = git::rev_parse(repo, "HEAD").ok_or("Could not resolve HEAD")?;
    let id: String = uuid::Uuid::new_v4().simple().to_string().chars().take(8).collect();
    let label = first_line(label, 80);
    let branch = format!("devdeck/{}-{id}", slug(&label));
    let dir = project_dir(project);
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let path = dir.join(&id);
    git::worktree_add(repo, &path, &branch, &base_sha)?;
    let w = WorktreeRef {
        id,
        project: project.to_string(),
        project_path: project_path.to_string(),
        path: path.to_string_lossy().to_string(),
        branch,
        base_branch: st.branch.clone().filter(|_| !st.detached),
        base_sha,
        label,
        created_at: now_ms(),
    };
    if let Err(e) = save(&w).and_then(|_| prepare(&w)) {
        let _ = remove(&w, true);
        return Err(e);
    }
    Ok(w)
}

/// Copy the declared files across and run the setup command, writing what
/// happened to the setup log.
fn prepare(w: &WorktreeRef) -> Result<(), String> {
    let cfg = load_worktree_config(&w.project_path);
    let src_root = Path::new(&w.project_path);
    let dst_root = Path::new(&w.path);
    let mut log = String::new();
    for rel in &cfg.copy {
        let src = src_root.join(rel);
        if !src.exists() {
            log.push_str(&format!("skip {rel}: not in the project\n"));
            continue;
        }
        match copy_tree(&src, &dst_root.join(rel)) {
            Ok(n) => log.push_str(&format!("copied {rel} ({n} file{})\n", if n == 1 { "" } else { "s" })),
            Err(e) => log.push_str(&format!("copy {rel} failed: {e}\n")),
        }
    }
    let mut result = Ok(());
    if let Some(cmd) = &cfg.setup {
        // A path-like command is the project's own script, inside the worktree
        // (the config loader has already refused anything that escapes).
        let file = if cmd.command.contains('/') { dst_root.join(&cmd.command).to_string_lossy().to_string() } else { cmd.command.clone() };
        let args: Vec<&str> = cmd.args.iter().map(|a| a.as_str()).collect();
        log.push_str(&format!("$ {} {}\n", cmd.command, cmd.args.join(" ")));
        let r = run(&file, &args, dst_root, RunOpts { timeout: Duration::from_secs(cfg.setup_timeout_secs), input: None });
        log.push_str(&r.stdout);
        log.push_str(&r.stderr);
        if !r.ok {
            result = Err(format!(
                "Worktree setup ({}) failed: {}. Full output: {}",
                cmd.command,
                truncate(&r.err_text("no output"), 300),
                setup_log_path(w).display()
            ));
        }
    }
    let _ = std::fs::write(setup_log_path(w), log);
    result
}

/// Recursive copy that skips symlinks. Returns the number of files copied.
fn copy_tree(src: &Path, dst: &Path) -> std::io::Result<usize> {
    let meta = std::fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        return Ok(0);
    }
    if meta.is_dir() {
        std::fs::create_dir_all(dst)?;
        let mut n = 0;
        for e in std::fs::read_dir(src)? {
            let e = e?;
            n += copy_tree(&e.path(), &dst.join(e.file_name()))?;
        }
        return Ok(n);
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(src, dst)?;
    Ok(1)
}

/// DevDeck worktrees of a project that still exist on disk, newest first.
pub fn list(project: &str) -> Vec<WorktreeRef> {
    let Ok(entries) = std::fs::read_dir(project_dir(project)) else { return vec![] };
    let mut out: Vec<WorktreeRef> = entries
        .flatten()
        .filter(|e| e.path().extension().map(|x| x == "json").unwrap_or(false))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|raw| serde_json::from_str::<WorktreeRef>(&raw).ok())
        .filter(|w| Path::new(&w.path).is_dir())
        .collect();
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    out
}

/// Only paths DevDeck made may be removed, whatever a record on disk says.
fn owned(w: &WorktreeRef) -> bool {
    let p = crate::util::normalize(Path::new(&w.path));
    p.starts_with(project_dir(&w.project)) && p != project_dir(&w.project)
}

/// Remove the worktree, discarding anything uncommitted in it, and, when
/// asked, delete its branch.
pub fn remove(w: &WorktreeRef, delete_branch: bool) -> Result<(), String> {
    if !owned(w) {
        return Err("That worktree is not one DevDeck created".into());
    }
    let repo = Path::new(&w.project_path);
    let path = Path::new(&w.path);
    if path.exists() {
        git::worktree_remove(repo, path, true)?;
    } else {
        let _ = run("git", &["worktree", "prune"], repo, RunOpts::default());
    }
    if delete_branch {
        // The branch may already be gone (deleted by hand, or never made).
        let has_branch = git::rev_parse(repo, &format!("refs/heads/{}", w.branch)).is_some();
        if has_branch {
            git::delete_branch(repo, &w.branch, true)?;
        }
    }
    let _ = std::fs::remove_file(meta_path(&w.project, &w.id));
    Ok(())
}

fn commit_message(w: &WorktreeRef) -> String {
    format!("DevDeck run: {}", w.label)
}

/// What the worktree changed since it forked: committed and uncommitted.
pub fn summary(w: &WorktreeRef) -> Option<git::DiffSummary> {
    git::diff_summary(Path::new(&w.path), &w.base_sha)
}

fn merged_path() -> PathBuf {
    root().join("merged.json")
}

/// Ids of worktrees that were merged into their project's checkout.
pub fn merged_ids() -> std::collections::HashSet<String> {
    let Ok(raw) = std::fs::read_to_string(merged_path()) else {
        return std::collections::HashSet::new();
    };
    serde_json::from_str::<Vec<String>>(&raw)
        .unwrap_or_default()
        .into_iter()
        .collect()
}

fn record_merged(id: &str) {
    let path = merged_path();
    let mut ids: Vec<String> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    if !ids.iter().any(|x| x == id) {
        ids.push(id.to_string());
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(&ids) {
        let _ = std::fs::write(path, json);
    }
}

/// Commit anything left uncommitted in the worktree, merge its branch into
/// the branch the project's checkout is on, then remove the worktree and
/// its branch. A predicted conflict stops before anything is changed.
pub fn merge(w: &WorktreeRef) -> Result<String, String> {
    git::commit_all(Path::new(&w.path), &commit_message(w))?;
    let msg = format!("Merge {} ({})", w.branch, commit_message(w));
    let done = git::merge_branch(Path::new(&w.project_path), &w.branch, &msg)?;
    record_merged(&w.id);
    match remove(w, true) {
        Ok(()) => Ok(format!("{done}. Worktree removed.")),
        Err(e) => Ok(format!("{done}, but the worktree could not be removed: {e}")),
    }
}

/// Commit anything uncommitted, push the branch and open a draft PR into
/// the branch the worktree forked from. The worktree is kept.
pub fn open_pr(w: &WorktreeRef, title: &str, body: &str) -> Result<String, String> {
    let wt = Path::new(&w.path);
    git::commit_all(wt, &commit_message(w))?;
    git::push_branch(wt, &w.branch)?;
    crate::github::create_pr(wt, title, body, w.base_branch.as_deref(), true).map(|u| u.unwrap_or_else(|| "Draft pull request opened".into()))
}

/// Extra system instructions for a run working in `w`.
pub fn instructions(w: &WorktreeRef) -> String {
    format!(
        "You are working in an isolated git worktree at {path} on branch {branch}, forked from {base}. \
         Make every change inside this directory. Other agents may be working in the project's main checkout \
         at {main} at the same time, so do not modify files there. You may commit on this branch; anything \
         left uncommitted is committed for you when the work is merged.",
        path = w.path,
        branch = w.branch,
        base = w.base_branch.clone().unwrap_or_else(|| w.base_sha.chars().take(10).collect()),
        main = w.project_path,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_are_branch_safe() {
        assert_eq!(slug("Fix the scanner's ~weird~ bug!"), "fix-the-scanner-s-weird-bug");
        assert_eq!(slug("   "), "run");
        assert!(slug(&"a".repeat(100)).len() <= 32);
        assert!(git::validate_branch(&format!("devdeck/{}-abcd1234", slug("Ünïcode: ok?"))).is_ok());
    }

    #[test]
    fn project_dirs_cannot_escape() {
        assert_eq!(dir_name(".."), "_..");
        assert_eq!(dir_name("a/b"), "a_b");
    }

    /// End to end against a scratch repository: create, change, merge.
    #[test]
    fn create_change_merge() {
        if run("git", &["--version"], Path::new("/"), RunOpts::default()).code != Some(0) {
            return;
        }
        let tmp = std::env::temp_dir().join(format!("devdeck-wt-{}", uuid::Uuid::new_v4().simple()));
        let repo = tmp.join("proj");
        std::fs::create_dir_all(&repo).unwrap();
        std::env::set_var("DEVDECK_HOME", tmp.join("home"));
        let g = |args: &[&str]| {
            let r = run("git", args, &repo, RunOpts::default());
            assert!(r.ok, "git {args:?}: {}", r.stderr);
        };
        g(&["init", "-q", "-b", "main"]);
        g(&["config", "user.email", "t@example.com"]);
        g(&["config", "user.name", "t"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        std::fs::write(repo.join("devdeck.json"), r#"{"worktree":{"copy":["local.env"]}}"#).unwrap();
        std::fs::write(repo.join(".gitignore"), "local.env\n").unwrap();
        std::fs::write(repo.join("local.env"), "SECRET=1\n").unwrap();
        g(&["add", "-A"]);
        g(&["commit", "-qm", "init"]);

        let p = repo.to_string_lossy().to_string();
        let w = create("proj", &p, "Change a.txt please").unwrap();
        assert!(w.branch.starts_with("devdeck/change-a-txt-please-"));
        assert!(Path::new(&w.path).join("local.env").exists(), "declared file copied");
        assert_eq!(list("proj").len(), 1);

        // A shell-style edit plus a new file, never committed by the "agent".
        std::fs::write(Path::new(&w.path).join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(Path::new(&w.path).join("b.txt"), "new\n").unwrap();
        let s = summary(&w).unwrap();
        assert!(s.uncommitted);
        assert_eq!(s.files.len(), 2);
        assert_eq!(s.added, 1);

        let msg = merge(&w).unwrap();
        assert!(msg.contains("Merged"), "{msg}");
        assert!(merged_ids().contains(&w.id));
        record_merged(&w.id);
        let raw = std::fs::read_to_string(merged_path()).unwrap();
        let saved: Vec<String> = serde_json::from_str(&raw).unwrap();
        assert_eq!(saved, vec![w.id.clone()]);
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "one\ntwo\n");
        assert!(repo.join("b.txt").exists());
        assert!(!Path::new(&w.path).exists());
        assert!(list("proj").is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
