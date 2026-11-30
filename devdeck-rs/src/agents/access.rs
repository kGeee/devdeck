//! What an agent may run without asking, per project.
//!
//! Headless Claude Code (`claude -p`) has nobody to answer a permission
//! prompt, so in "Make changes" mode every shell command outside an
//! allowlist used to be refused: 98 refusals over 35 runs, mostly the
//! project's own build and test commands. Two things fix that:
//!
//! - Rules, passed as `--allowedTools`: sensible defaults read from the
//!   project (its scripts, type checker, test runner, read-only tools), plus
//!   anything you chose to always allow.
//! - Live approvals: anything not covered is routed to DevDeck's `approve`
//!   MCP tool (orch/bridge.rs), which asks you in the app and waits.
//!
//! Rules use Claude Code's syntax: `Bash(npm run build:*)` allows any
//! command starting with `npm run build`; `Bash(npm test)` only that exact
//! command; a bare tool name (`WebFetch`) allows the tool outright.

use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    /// Proposed by DevDeck from the project's files.
    Default,
    /// Chosen by you, in the Access panel or an approval card.
    You,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    pub pattern: String,
    pub origin: Origin,
}

/// What is saved per project. Defaults are recomputed each launch from the
/// project's files; only your choices are stored, including the defaults
/// you switched off.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Saved {
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub deny: Vec<String>,
    #[serde(default)]
    pub removed_defaults: Vec<String>,
    /// Ask in the app for anything not covered (on unless switched off).
    #[serde(default = "yes")]
    pub ask_live: bool,
}

fn yes() -> bool {
    true
}

/// The rules in force for a project: defaults you kept, then your own.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Access {
    pub allow: Vec<Rule>,
    pub deny: Vec<String>,
    pub ask_live: bool,
}

impl Access {
    pub fn allow_patterns(&self) -> Vec<String> {
        self.allow.iter().map(|r| r.pattern.clone()).collect()
    }

    /// Whether a tool call is already allowed (or denied) by these rules.
    pub fn decide(&self, tool: &str, command: Option<&str>) -> Option<bool> {
        if self.deny.iter().any(|p| matches(p, tool, command)) {
            return Some(false);
        }
        if self.allow.iter().any(|r| matches(&r.pattern, tool, command)) {
            return Some(true);
        }
        None
    }
}

fn store_path(project: &str) -> std::path::PathBuf {
    let safe: String = project.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' }).collect();
    crate::config::data_dir().join("access").join(format!("{safe}.json"))
}

pub fn saved(project: &str) -> Saved {
    std::fs::read_to_string(store_path(project))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Saved { ask_live: true, ..Default::default() })
}

pub fn save(project: &str, s: &Saved) -> Result<(), String> {
    let path = store_path(project);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(s).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

/// The rules in force for a project at `path`.
pub fn load(project: &str, path: &str) -> Access {
    combine(defaults(Path::new(path)), &saved(project))
}

fn combine(defaults: Vec<String>, s: &Saved) -> Access {
    let mut allow: Vec<Rule> = defaults
        .into_iter()
        .filter(|d| !s.removed_defaults.contains(d))
        .map(|pattern| Rule { pattern, origin: Origin::Default })
        .collect();
    for p in &s.allow {
        if !allow.iter().any(|r| &r.pattern == p) {
            allow.push(Rule { pattern: p.clone(), origin: Origin::You });
        }
    }
    Access { allow, deny: s.deny.clone(), ask_live: s.ask_live }
}

/// Always allow `pattern` for this project.
pub fn allow_always(project: &str, pattern: &str) -> Result<(), String> {
    let mut s = saved(project);
    s.removed_defaults.retain(|d| d != pattern);
    s.deny.retain(|d| d != pattern);
    if !s.allow.iter().any(|p| p == pattern) {
        s.allow.push(pattern.to_string());
    }
    save(project, &s)
}

/// Stop allowing `pattern`, whether it was a default or your own.
pub fn remove(project: &str, pattern: &str, was_default: bool) -> Result<(), String> {
    let mut s = saved(project);
    s.allow.retain(|p| p != pattern);
    if was_default && !s.removed_defaults.iter().any(|d| d == pattern) {
        s.removed_defaults.push(pattern.to_string());
    }
    save(project, &s)
}

/* ── Defaults from the project's own files ────────────────────────────── */

/// Commands that only read, and are useful in any project.
pub const READ_ONLY: &[&str] = &[
    "Bash(ls:*)", "Bash(cat:*)", "Bash(head:*)", "Bash(tail:*)", "Bash(wc:*)", "Bash(grep:*)", "Bash(rg:*)", "Bash(pwd)",
    "Bash(which:*)", "Bash(file:*)", "Bash(git status:*)", "Bash(git diff:*)", "Bash(git log:*)", "Bash(git show:*)",
    "Bash(git blame:*)", "Bash(git rev-parse:*)",
];

/// Script names left out of the defaults: they reach outside the machine.
fn risky_script(name: &str) -> bool {
    let n = name.to_lowercase();
    ["deploy", "publish", "release", "prod", "upload", "push"].iter().any(|w| n.contains(w))
}

/// The project's own commands first (what a person scans for), then the
/// read-only tools every project gets.
pub fn defaults(root: &Path) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |r: String| {
        if !out.contains(&r) {
            out.push(r);
        }
    };

    if let Some(pkg) = std::fs::read_to_string(root.join("package.json")).ok().and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()) {
        let pm = if root.join("pnpm-lock.yaml").exists() {
            "pnpm"
        } else if root.join("yarn.lock").exists() {
            "yarn"
        } else if root.join("bun.lockb").exists() || root.join("bun.lock").exists() {
            "bun"
        } else {
            "npm"
        };
        if let Some(scripts) = pkg.get("scripts").and_then(|s| s.as_object()) {
            for name in scripts.keys().filter(|n| !risky_script(n)) {
                add(format!("Bash({pm} run {name}:*)"));
                if matches!(name.as_str(), "test" | "lint" | "build" | "typecheck") {
                    add(format!("Bash({pm} {name}:*)"));
                }
            }
        }
        let has = |dep: &str| ["dependencies", "devDependencies"].iter().any(|k| pkg.get(k).and_then(|d| d.get(dep)).is_some());
        let x = if pm == "pnpm" { "pnpm exec" } else if pm == "bun" { "bunx" } else { "npx" };
        for (dep, cmd) in [
            ("typescript", "tsc"),
            ("vitest", "vitest"),
            ("jest", "jest"),
            ("eslint", "eslint"),
            ("@biomejs/biome", "biome"),
            ("playwright", "playwright test"),
            ("@playwright/test", "playwright test"),
        ] {
            if has(dep) {
                add(format!("Bash({x} {cmd}:*)"));
                if x != "npx" {
                    add(format!("Bash(npx {cmd}:*)"));
                }
            }
        }
        if has("prettier") {
            add(format!("Bash({x} prettier --check:*)"));
        }
        if has("vite") {
            add(format!("Bash({x} vite build:*)"));
        }
        if has("next") {
            add(format!("Bash({x} next build:*)"));
            add(format!("Bash({x} next lint:*)"));
        }
    }
    if root.join("Cargo.toml").exists() {
        for c in ["build", "check", "test", "clippy", "fmt", "tree", "metadata"] {
            add(format!("Bash(cargo {c}:*)"));
        }
    }
    if root.join("go.mod").exists() {
        for c in ["build", "test", "vet"] {
            add(format!("Bash(go {c}:*)"));
        }
    }
    if root.join("pyproject.toml").exists() || root.join("requirements.txt").exists() {
        for c in ["pytest", "python -m pytest", "ruff check", "mypy", "uv run pytest"] {
            add(format!("Bash({c}:*)"));
        }
    }
    if let Ok(mk) = std::fs::read_to_string(root.join("Makefile")) {
        for target in ["test", "build", "check", "lint", "fmt"] {
            if mk.lines().any(|l| l.starts_with(&format!("{target}:"))) {
                add(format!("Bash(make {target}:*)"));
            }
        }
    }
    for r in READ_ONLY {
        add(r.to_string());
    }
    out
}

/* ── Matching and suggestions ─────────────────────────────────────────── */

/// The command an agent means, without `cd somewhere &&` or `VAR=x` up front.
pub fn core_command(cmd: &str) -> &str {
    let mut c = cmd.trim();
    loop {
        if let Some(rest) = c.strip_prefix("cd ") {
            match rest.find("&&") {
                Some(i) => c = rest[i + 2..].trim_start(),
                None => return c,
            }
        } else if let Some(first) = c.split_whitespace().next().filter(|w| w.contains('=') && !w.starts_with('-') && w.split('=').next().map(|k| k.chars().all(|ch| ch.is_ascii_uppercase() || ch == '_') && !k.is_empty()).unwrap_or(false)) {
            c = c[first.len()..].trim_start();
        } else {
            return c;
        }
    }
}

/// Whether `pattern` covers a call of `tool` (with `command` for Bash).
pub fn matches(pattern: &str, tool: &str, command: Option<&str>) -> bool {
    let Some(open) = pattern.find('(').filter(|_| pattern.ends_with(')')) else {
        return pattern == tool;
    };
    if &pattern[..open] != tool {
        return false;
    }
    let inner = &pattern[open + 1..pattern.len() - 1];
    let Some(cmd) = command.map(core_command) else { return false };
    // A command that chains or pipes into another is judged as a whole: a
    // prefix rule only covers it when every part is covered.
    let parts = split_chain(cmd);
    if parts.len() > 1 {
        return false;
    }
    match inner.strip_suffix(":*") {
        Some(prefix) => cmd == prefix || cmd.starts_with(&format!("{prefix} ")),
        None => cmd == inner,
    }
}

/// Split on `&&`, `||`, `;` and `|` outside quotes.
fn split_chain(cmd: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut start, mut quote) = (0usize, None::<char>);
    let b = cmd.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i] as char;
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c == ';' || c == '|' || (c == '&' && b.get(i + 1) == Some(&b'&')) => {
                parts.push(cmd[start..i].trim());
                i += if c != ';' && b.get(i + 1) == Some(&b[i]) { 2 } else { 1 };
                start = i;
                continue;
            }
            None => {}
        }
        i += 1;
    }
    parts.push(cmd[start..].trim());
    parts.into_iter().filter(|p| !p.is_empty()).collect()
}

/// A reusable rule for a command you allow "always": its program and, when
/// it reads like a subcommand, the next word or two.
pub fn suggest(tool: &str, command: Option<&str>) -> String {
    let Some(cmd) = command.map(core_command).filter(|c| !c.is_empty()) else {
        return tool.to_string();
    };
    let words: Vec<&str> = cmd.split_whitespace().collect();
    let sub = |w: &str| !w.starts_with('-') && !w.contains('/') && !w.contains('.') && !w.contains('=') && w.len() < 24;
    let mut take = 1;
    if words.len() > 1 && sub(words[1]) {
        take = 2;
        // `npm run build`, `npx vitest run`, `pnpm exec tsc`: keep the third.
        let runner = matches!(words[0], "npm" | "pnpm" | "yarn" | "bun" | "npx" | "bunx" | "uv" | "poetry" | "python" | "python3")
            && matches!(words[1], "run" | "exec" | "x" | "-m");
        if runner && words.len() > 2 && sub(words[2]) {
            take = 3;
        }
    }
    format!("{tool}({}:*)", words[..take].join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_rules_cover_their_commands_only() {
        assert!(matches("Bash(npm run build:*)", "Bash", Some("npm run build")));
        assert!(matches("Bash(npm run build:*)", "Bash", Some("npm run build -- --watch=false")));
        assert!(matches("Bash(npm run build:*)", "Bash", Some("cd /repo && npm run build")));
        assert!(matches("Bash(npm run build:*)", "Bash", Some("NODE_ENV=test npm run build")));
        assert!(!matches("Bash(npm run build:*)", "Bash", Some("npm run builder")));
        assert!(!matches("Bash(npm run build:*)", "Bash", Some("npm run build && rm -rf /")));
        assert!(!matches("Bash(npm run build:*)", "Bash", Some("npm run build | sh")));
        assert!(matches("Bash(npm test)", "Bash", Some("npm test")));
        assert!(!matches("Bash(npm test)", "Bash", Some("npm test -- x")));
        assert!(matches("WebFetch", "WebFetch", None));
        assert!(!matches("Bash(ls:*)", "Read", Some("ls")));
    }

    #[test]
    fn suggestions_are_reusable() {
        assert_eq!(suggest("Bash", Some("npx vitest run src/batches")), "Bash(npx vitest:*)");
        assert_eq!(suggest("Bash", Some("npm run build -- --x")), "Bash(npm run build:*)");
        assert_eq!(suggest("Bash", Some("cd /repo && sqlite3 .wrangler/state.db 'select 1'")), "Bash(sqlite3:*)");
        assert_eq!(suggest("Bash", Some("node -e 'console.log(1)'")), "Bash(node:*)");
        assert_eq!(suggest("Bash", Some("docker compose up")), "Bash(docker compose:*)");
        assert_eq!(suggest("WebFetch", None), "WebFetch");
    }

    #[test]
    fn defaults_come_from_the_project() {
        let dir = std::env::temp_dir().join(format!("devdeck-access-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(
            dir.join("package.json"),
            r#"{"scripts":{"build":"vite build","test":"vitest","deploy":"wrangler deploy"},"devDependencies":{"typescript":"5","vitest":"2"}}"#,
        )
        .unwrap();
        std::fs::write(dir.join("pnpm-lock.yaml"), "").unwrap();
        let d = defaults(&dir);
        assert!(d.contains(&"Bash(pnpm run build:*)".to_string()), "{d:?}");
        assert!(d.contains(&"Bash(pnpm test:*)".to_string()), "{d:?}");
        assert!(d.contains(&"Bash(pnpm exec tsc:*)".to_string()) && d.contains(&"Bash(npx tsc:*)".to_string()), "{d:?}");
        assert!(!d.iter().any(|r| r.contains("deploy")), "deploy scripts stay out: {d:?}");
        assert!(d.contains(&"Bash(git diff:*)".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn your_choices_override_defaults() {
        let s = Saved { allow: vec!["Bash(make deploy:*)".into()], deny: vec!["Bash(rm:*)".into()], removed_defaults: vec!["Bash(cat:*)".into()], ask_live: true };
        let a = combine(vec!["Bash(cat:*)".into(), "Bash(ls:*)".into()], &s);
        assert_eq!(a.allow_patterns(), vec!["Bash(ls:*)".to_string(), "Bash(make deploy:*)".to_string()]);
        assert_eq!(a.decide("Bash", Some("rm -rf x")), Some(false));
        assert_eq!(a.decide("Bash", Some("ls src")), Some(true));
        assert_eq!(a.decide("Bash", Some("cat x")), None);
    }
}
