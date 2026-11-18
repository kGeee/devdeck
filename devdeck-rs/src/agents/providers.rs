//! CLI launch specs and credential preflight for each provider.

use regex::Regex;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::types::{Mode, Provider, ProviderInfo, PROVIDERS};
use crate::exec::{run, RunOpts};
use crate::util::home;

pub struct SpawnSpec {
    pub file: String,
    pub args: Vec<String>,
}

/// Optional launch settings. Each CLI supports a different subset; what one
/// cannot take as a flag is dropped (budget) or folded into the prompt
/// (extra instructions).
#[derive(Debug, Clone, Default)]
pub struct SpawnExtras {
    pub model: Option<String>,
    pub budget_usd: Option<f64>,
    /// Appended to the system prompt where the CLI allows it.
    pub instructions: Option<String>,
    /// Claude only: subagent definitions for `--agents`.
    pub agents_json: Option<String>,
    /// Claude only: rules for `--disallowedTools`.
    pub disallowed: Vec<String>,
}

fn clean(v: &Option<String>) -> Option<&str> {
    v.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

/// For CLIs without a system-prompt flag the instructions lead the prompt.
fn with_instructions(prompt: &str, extra: &SpawnExtras) -> String {
    match clean(&extra.instructions) {
        Some(i) => format!("{i}\n\n---\n\n{prompt}"),
        None => prompt.to_string(),
    }
}

/// One access vocabulary across three CLIs that each spell it differently.
/// stdin is always null when spawning: every one of these reads a piped
/// stdin and would block forever on input that is never coming.
pub fn build_spawn(provider: Provider, prompt: &str, cwd: &str, mode: Mode, resume: Option<&str>, extra: &SpawnExtras) -> SpawnSpec {
    let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    match provider {
        Provider::Claude => {
            let permission = match mode {
                Mode::Plan => "plan",
                Mode::Edit => "acceptEdits",
                Mode::Full => "bypassPermissions",
            };
            let mut args = v(&["-p", prompt, "--output-format", "stream-json", "--verbose", "--forward-subagent-text", "--permission-mode", permission]);
            if let Some(m) = clean(&extra.model) {
                args.extend(v(&["--model", m]));
            }
            if let Some(b) = extra.budget_usd.filter(|b| *b > 0.0) {
                args.extend(v(&["--max-budget-usd", &format!("{b:.2}")]));
            }
            if let Some(i) = clean(&extra.instructions) {
                args.extend(v(&["--append-system-prompt", i]));
            }
            if let Some(a) = clean(&extra.agents_json) {
                args.extend(v(&["--agents", a]));
            }
            if !extra.disallowed.is_empty() {
                args.push("--disallowedTools".into());
                args.push(extra.disallowed.join(","));
            }
            if let Some(r) = resume {
                args.extend(v(&["--resume", r]));
            }
            SpawnSpec { file: "claude".into(), args }
        }
        Provider::Codex => {
            let sandbox = match mode {
                Mode::Plan => "read-only",
                Mode::Edit => "workspace-write",
                Mode::Full => "danger-full-access",
            };
            let mut args = v(&["exec", "--json", "--sandbox", sandbox, "-C", cwd, "--skip-git-repo-check"]);
            if mode == Mode::Full {
                args.push("--dangerously-bypass-approvals-and-sandbox".into());
            }
            if let Some(m) = clean(&extra.model) {
                args.extend(v(&["-m", m]));
            }
            if let Some(r) = resume {
                args.extend(v(&["resume", r]));
            }
            args.push(with_instructions(prompt, extra));
            SpawnSpec { file: "codex".into(), args }
        }
        Provider::Gemini => {
            let approval = match mode {
                Mode::Plan => "default",
                Mode::Edit => "auto_edit",
                Mode::Full => "yolo",
            };
            let mut args = v(&["-o", "stream-json", "--approval-mode", approval]);
            if let Some(m) = clean(&extra.model) {
                args.extend(v(&["-m", m]));
            }
            if let Some(r) = resume {
                args.extend(v(&["--resume", r]));
            }
            args.push(with_instructions(prompt, extra));
            SpawnSpec { file: "gemini".into(), args }
        }
    }
}

fn version_of(bin: &str) -> Option<String> {
    let r = run(bin, &["--version"], &home(), RunOpts { timeout: Duration::from_secs(8), input: None });
    if !r.ok {
        return None;
    }
    let re = Regex::new(r"\d+\.\d+\.\d+").unwrap();
    re.find(&r.stdout)
        .map(|m| m.as_str().to_string())
        .or_else(|| r.stdout.lines().next().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()))
}

fn env(k: &str) -> bool {
    std::env::var(k).map(|v| !v.is_empty()).unwrap_or(false)
}

/// Conservative: only reports not-ready for conditions provable locally.
fn readiness(p: Provider) -> (bool, Option<String>) {
    let h = home();
    match p {
        // OAuth lives in the macOS keychain, so a missing file proves nothing.
        Provider::Claude => (true, None),
        Provider::Codex => {
            if env("OPENAI_API_KEY") || h.join(".codex/auth.json").exists() {
                (true, None)
            } else {
                (false, Some("Not signed in — run `codex login`.".into()))
            }
        }
        Provider::Gemini => {
            if env("GEMINI_API_KEY") || env("GOOGLE_API_KEY") {
                return (true, None);
            }
            let oauth = h.join(".gemini/google_accounts.json").exists();
            if oauth && !env("GOOGLE_CLOUD_PROJECT") && !env("GOOGLE_CLOUD_PROJECT_ID") {
                return (
                    false,
                    Some("Signed in with a Workspace account — set GOOGLE_CLOUD_PROJECT (or GEMINI_API_KEY) before running.".into()),
                );
            }
            if !oauth {
                return (false, Some("Not signed in — run `gemini` once to authenticate.".into()));
            }
            (true, None)
        }
    }
}

static CACHE: Mutex<Option<(Instant, Vec<ProviderInfo>)>> = Mutex::new(None);

/// Install + credential status per CLI. Cached 30s: each miss is 3 spawns.
pub fn providers(force: bool) -> Vec<ProviderInfo> {
    if !force {
        if let Some((at, data)) = CACHE.lock().unwrap().as_ref() {
            if at.elapsed() < Duration::from_secs(30) {
                return data.clone();
            }
        }
    }
    let handles: Vec<_> = PROVIDERS
        .iter()
        .map(|&id| {
            std::thread::spawn(move || match version_of(id.id()) {
                None => ProviderInfo {
                    id,
                    installed: false,
                    version: None,
                    ready: false,
                    reason: Some(format!("`{}` is not on PATH.", id.id())),
                },
                Some(v) => {
                    let (ready, reason) = readiness(id);
                    ProviderInfo { id, installed: true, version: Some(v), ready, reason }
                }
            })
        })
        .collect();
    let data: Vec<ProviderInfo> = handles.into_iter().filter_map(|h| h.join().ok()).collect();
    *CACHE.lock().unwrap() = Some((Instant::now(), data.clone()));
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extras_map_to_each_cli() {
        let x = SpawnExtras {
            model: Some("sonnet".into()),
            budget_usd: Some(2.5),
            instructions: Some("Stay in the worktree.".into()),
            agents_json: Some("{}".into()),
            disallowed: vec!["Task(Plan)".into(), "Agent(Plan)".into()],
        };
        let c = build_spawn(Provider::Claude, "do it", "/p", Mode::Edit, None, &x);
        let a = c.args.join(" ");
        assert!(a.contains("--model sonnet") && a.contains("--max-budget-usd 2.50") && a.contains("--append-system-prompt Stay in the worktree."), "{a}");
        assert!(a.contains("--agents {}") && a.contains("--disallowedTools Task(Plan),Agent(Plan)"), "{a}");
        let k = build_spawn(Provider::Codex, "do it", "/p", Mode::Edit, Some("t1"), &x);
        assert!(!k.args.iter().any(|s| s == "--agents"), "Codex has no subagents");
        assert_eq!(k.args.last().unwrap(), "Stay in the worktree.\n\n---\n\ndo it");
        let i = k.args.iter().position(|s| s == "-m").unwrap();
        assert!(i < k.args.iter().position(|s| s == "resume").unwrap());
        let none = build_spawn(Provider::Claude, "do it", "/p", Mode::Plan, None, &SpawnExtras::default());
        assert!(!none.args.iter().any(|s| s == "--model" || s == "--max-budget-usd"));
    }
}
