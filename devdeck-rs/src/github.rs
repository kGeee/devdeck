//! GitHub access via the `gh` CLI.
//!
//! The critical rule: never let `gh` infer the base repo. On a fork with an
//! `upstream` remote, a bare `gh pr merge` resolves to the upstream owner's
//! repository. Every invocation passes the repo explicitly.

use serde_json::Value;
use std::path::Path;
use std::time::Duration;

use crate::exec::{run, RunOpts};
use crate::git::repo_info;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckState {
    Success,
    Failure,
    Pending,
    Neutral,
}

#[derive(Debug, Clone)]
pub struct PrCheck {
    pub name: String,
    pub state: CheckState,
    pub url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub is_draft: bool,
    pub head: String,
    pub base: String,
    pub url: String,
    pub author: String,
    pub created_at: String,
    pub updated_at: String,
    pub additions: i64,
    pub deletions: i64,
    pub changed_files: i64,
    /// "" from gh normalised to None.
    pub review_decision: Option<String>,
    pub checks: Vec<PrCheck>,
}

#[derive(Debug, Clone, Default)]
pub struct Slugs {
    /// From origin — where branches and PR heads live.
    pub push_repo: Option<String>,
    /// Where PRs are listed, opened and merged.
    pub base_repo: Option<String>,
    pub is_fork: bool,
}

#[derive(Debug, Clone, Default)]
pub struct GitHubView {
    /// False when there is no GitHub origin — not an error state.
    pub available: bool,
    pub reason: Option<String>,
    pub push_repo: Option<String>,
    pub base_repo: Option<String>,
    pub is_fork: bool,
    pub default_branch: Option<String>,
    pub is_private: bool,
    pub prs: Vec<PullRequest>,
}

const PR_FIELDS: &str = "number,title,state,isDraft,headRefName,baseRefName,url,author,createdAt,updatedAt,additions,deletions,changedFiles,reviewDecision,statusCheckRollup";

/// "owner/repo" from an https or ssh remote URL.
pub fn slug_from_remote(url: &str) -> Option<String> {
    let re = regex::Regex::new(r"github\.com[/:]([^/]+)/(.+?)(?:\.git)?/?$").unwrap();
    re.captures(url).map(|c| format!("{}/{}", &c[1], &c[2]))
}

pub fn resolve_slugs(dir: &Path) -> Slugs {
    let info = repo_info(dir);
    if !info.is_repo {
        return Slugs::default();
    }
    let Some(origin) = info.remote("origin") else { return Slugs::default() };
    let push = slug_from_remote(origin);
    let upstream = info.remote("upstream").and_then(slug_from_remote);
    // Only a fork when upstream genuinely points somewhere else.
    let is_fork = upstream.is_some() && upstream != push;
    Slugs { base_repo: if is_fork { upstream } else { push.clone() }, push_repo: push, is_fork }
}

/// gh exit codes are inconsistent; reject stdout that is not JSON instead.
fn parse_json(stdout: &str) -> Option<Value> {
    let s = stdout.trim();
    if !s.starts_with('[') && !s.starts_with('{') {
        return None;
    }
    serde_json::from_str(s).ok()
}

fn map_conclusion(v: &str) -> CheckState {
    match v.to_uppercase().as_str() {
        "SUCCESS" => CheckState::Success,
        "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" | "STARTUP_FAILURE" => CheckState::Failure,
        "PENDING" | "EXPECTED" | "QUEUED" | "IN_PROGRESS" => CheckState::Pending,
        _ => CheckState::Neutral,
    }
}

fn st(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

/// statusCheckRollup mixes CheckRun and StatusContext; normalise both.
fn normalise_checks(rollup: Option<&Value>) -> Vec<PrCheck> {
    let Some(arr) = rollup.and_then(|r| r.as_array()) else { return vec![] };
    arr.iter()
        .filter_map(|c| match c.get("__typename").and_then(|t| t.as_str()) {
            Some("CheckRun") => {
                let name = st(c, "name");
                let wf = st(c, "workflowName");
                Some(PrCheck {
                    name: if wf.is_empty() { name } else { format!("{wf} / {name}") },
                    state: if st(c, "status") != "COMPLETED" {
                        CheckState::Pending
                    } else {
                        map_conclusion(&st(c, "conclusion"))
                    },
                    url: c.get("detailsUrl").and_then(|u| u.as_str()).map(String::from),
                })
            }
            Some("StatusContext") => Some(PrCheck {
                name: st(c, "context"),
                state: map_conclusion(&st(c, "state")),
                url: c.get("targetUrl").and_then(|u| u.as_str()).map(String::from),
            }),
            _ => None,
        })
        .collect()
}

fn normalise_pr(raw: &Value) -> PullRequest {
    let n = |k: &str| raw.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
    let rd = st(raw, "reviewDecision");
    PullRequest {
        number: raw.get("number").and_then(|v| v.as_u64()).unwrap_or(0),
        title: st(raw, "title"),
        state: st(raw, "state"),
        is_draft: raw.get("isDraft").and_then(|v| v.as_bool()).unwrap_or(false),
        head: st(raw, "headRefName"),
        base: st(raw, "baseRefName"),
        url: st(raw, "url"),
        author: raw
            .get("author")
            .and_then(|a| a.get("login"))
            .and_then(|l| l.as_str())
            .unwrap_or("unknown")
            .to_string(),
        created_at: st(raw, "createdAt"),
        updated_at: st(raw, "updatedAt"),
        additions: n("additions"),
        deletions: n("deletions"),
        changed_files: n("changedFiles"),
        review_decision: (!rd.is_empty()).then_some(rd),
        checks: normalise_checks(raw.get("statusCheckRollup")),
    }
}

pub fn view(dir: &Path) -> GitHubView {
    let unavailable = |reason: String| GitHubView { reason: Some(reason), ..Default::default() };
    let slugs = resolve_slugs(dir);
    let Some(base) = slugs.base_repo.clone() else {
        return unavailable("No GitHub remote configured".into());
    };

    // `gh repo view` takes the repo positionally (it rejects --repo).
    let dir_a = dir.to_path_buf();
    let base_a = base.clone();
    let repo_thread = std::thread::spawn(move || {
        run(
            "gh",
            &["repo", "view", &base_a, "--json", "defaultBranchRef,isPrivate,nameWithOwner"],
            &dir_a,
            RunOpts { timeout: Duration::from_secs(20), input: None },
        )
    });
    let pr_res = run(
        "gh",
        &["pr", "list", "--repo", &base, "--json", PR_FIELDS, "--limit", "30"],
        dir,
        RunOpts { timeout: Duration::from_secs(25), input: None },
    );
    let repo_res = repo_thread.join().unwrap_or_default();

    let Some(repo) = parse_json(&repo_res.stdout) else {
        let e = repo_res.stderr.trim();
        return unavailable(if e.is_empty() { "Could not reach GitHub for this repository".into() } else { e.into() });
    };
    let prs = parse_json(&pr_res.stdout)
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .map(normalise_pr)
        .collect();

    GitHubView {
        available: true,
        reason: None,
        push_repo: slugs.push_repo,
        base_repo: slugs.base_repo,
        is_fork: slugs.is_fork,
        default_branch: repo
            .get("defaultBranchRef")
            .and_then(|d| d.get("name"))
            .and_then(|n| n.as_str())
            .map(String::from),
        is_private: repo.get("isPrivate").and_then(|v| v.as_bool()).unwrap_or(false),
        prs,
    }
}

/// Open a PR from the current branch. Returns the PR URL.
pub fn create_pr(dir: &Path, title: &str, body: &str, base: Option<&str>, draft: bool) -> Result<Option<String>, String> {
    let title = title.trim();
    if title.is_empty() {
        return Err("A title is required".into());
    }
    let status = crate::git::status(dir);
    let Some(status) = status.filter(|s| !s.detached && !s.unborn && s.branch.is_some()) else {
        return Err("A PR needs a checked-out branch with commits".into());
    };
    let head = status.branch.unwrap();
    let v = view(dir);
    if !v.available {
        return Err(v.reason.unwrap_or_else(|| "GitHub is not available for this project".into()));
    }
    let base = base
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(String::from)
        .unwrap_or_else(|| v.default_branch.clone().unwrap_or_else(|| "main".into()));
    if base == head && !v.is_fork {
        return Err(format!("Cannot open a PR from {base} into itself"));
    }
    let base_repo = v.base_repo.clone().unwrap();
    // On a fork the head must be owner-qualified, or GitHub looks for the
    // branch in the base repo and 404s.
    let head_arg = match (&v.push_repo, v.is_fork) {
        (Some(push), true) => format!("{}:{head}", push.split('/').next().unwrap_or("")),
        _ => head,
    };
    let mut args = vec![
        "pr", "create", "--repo", &base_repo, "--title", title, "--base", &base, "--head", &head_arg, "--body-file", "-",
    ];
    if draft {
        args.push("--draft");
    }
    let r = run("gh", &args, dir, RunOpts { timeout: Duration::from_secs(40), input: Some(body) });
    if !r.ok {
        return Err(r.err_text("Failed to create PR"));
    }
    Ok(r.stdout.lines().find(|l| l.starts_with("http")).map(String::from))
}

/// Merge a PR. `confirm` must equal the PR number (typed confirmation).
pub fn merge_pr(dir: &Path, number: u64, method: &str, delete_branch: bool, confirm: &str) -> Result<String, String> {
    if confirm.trim() != number.to_string() {
        return Err("Confirmation did not match the PR number".into());
    }
    if !matches!(method, "squash" | "merge" | "rebase") {
        return Err("method must be squash, merge or rebase".into());
    }
    let slugs = resolve_slugs(dir);
    let Some(base) = slugs.base_repo else { return Err("No GitHub remote configured".into()) };
    let n = number.to_string();
    let flag = format!("--{method}");
    let mut args = vec!["pr", "merge", &n, "--repo", &base, &flag];
    if delete_branch {
        args.push("--delete-branch");
    }
    let r = run("gh", &args, dir, RunOpts { timeout: Duration::from_secs(60), input: None });
    if r.ok {
        Ok(base)
    } else {
        Err(r.err_text("Failed to merge"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slugs() {
        assert_eq!(slug_from_remote("git@github.com:kGeee/pixelpane.git").as_deref(), Some("kGeee/pixelpane"));
        assert_eq!(slug_from_remote("https://github.com/o/r").as_deref(), Some("o/r"));
        assert_eq!(slug_from_remote("https://gitlab.com/o/r"), None);
    }
}
