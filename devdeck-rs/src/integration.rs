//! Wiring Claude Code to the agent-log pipeline a release bundle ships.
//!
//! Claude Code's hooks and MCP config need a command that keeps working when
//! DevDeck.app is moved or updated. They point at a small launcher,
//! `~/.devdeck/bin/agentlog-node`, which DevDeck rewrites on every launch to
//! run the bundle's Node on the bundle's agent-log-db scripts:
//!
//!   agentlog-node scripts/stop-hook.mjs    (Stop hook)
//!   agentlog-node dist/server.js           (MCP server)
//!
//! Secrets stay out of the bundle in `~/.devdeck/agentlog.env` (mode 0600).
//!
//! Nothing here touches `~/.claude` without the user pressing the button in
//! the Memory pane, and `settings.json` is backed up first.

use serde_json::Value;
use std::path::{Path, PathBuf};

use crate::util::home;

pub const SHIM_NAME: &str = "agentlog-node";
const MCP_NAME: &str = "agent-log-db";

/// (hook event, script under agent-log-db/scripts) as agent-log-db installs them.
const HOOKS: [(&str, &str); 3] = [
    ("SessionStart", "session-recall.mjs"),
    ("Stop", "stop-hook.mjs"),
    ("UserPromptSubmit", "prompt-recall.mjs"),
];

pub fn shim_path() -> PathBuf {
    crate::config::bin_dir().join(SHIM_NAME)
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/* ── Launcher shim ─────────────────────────────────────────────────────── */

fn shim_text(resources: &Path, env_file: &Path) -> String {
    let res = sh_quote(&resources.to_string_lossy());
    let env = sh_quote(&env_file.to_string_lossy());
    format!(
        r#"#!/bin/sh
# Written by DevDeck on every launch — edits are overwritten.
# Runs an agent-log-db script on the Node runtime bundled in DevDeck.app.
#   usage: {SHIM_NAME} <path under agentlog/> [args...]
RES={res}
ENV_FILE={env}
script=$1
shift
if [ ! -x "$RES/runtime/node" ]; then
  # Never block Claude Code: a missing app just means no memory this turn.
  echo "{SHIM_NAME}: DevDeck.app is not at $RES any more; open DevDeck once to repair this launcher" >&2
  exit 0
fi
if [ -f "$ENV_FILE" ]; then
  exec "$RES/runtime/node" --env-file="$ENV_FILE" "$RES/agentlog/$script" "$@"
fi
exec "$RES/runtime/node" "$RES/agentlog/$script" "$@"
"#
    )
}

/// Write `~/.devdeck/bin/agentlog-node` for the bundle we are running from.
/// No-op outside a release bundle, and when macOS is running the app from a
/// translocated (temporary, read-only) copy — that path vanishes on quit.
pub fn ensure_shim() -> Result<Option<PathBuf>, String> {
    let Some(res) = crate::config::bundle_resources() else { return Ok(None) };
    if res.to_string_lossy().contains("/AppTranslocation/") {
        return Err("DevDeck is running from a temporary location. Move DevDeck.app to Applications and reopen it.".into());
    }
    let text = shim_text(&res, &crate::config::agentlog_env_file());
    let path = shim_path();
    if std::fs::read_to_string(&path).ok().as_deref() == Some(text.as_str()) {
        return Ok(Some(path));
    }
    let dir = crate::config::bin_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // Write-then-rename: a hook may be executing the old launcher right now.
    let tmp = dir.join(format!(".{SHIM_NAME}.{}", std::process::id()));
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    set_mode(&tmp, 0o755)?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    Ok(Some(path))
}

fn set_mode(p: &Path, mode: u32) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/* ── Secrets file ──────────────────────────────────────────────────────── */

/// Copy the checkout's `.env` into `~/.devdeck/agentlog.env`. Never overwrites.
pub fn import_env_from_checkout() -> Result<String, String> {
    let src = crate::agentlog::checkout_dir().join(".env");
    let dst = crate::config::agentlog_env_file();
    if dst.exists() {
        return Err(format!("{} already exists", dst.display()));
    }
    let text = std::fs::read_to_string(&src).map_err(|_| format!("No {} to import", src.display()))?;
    write_private(&dst, &text)?;
    Ok(format!("Copied {} → {}", src.display(), dst.display()))
}

/// Set keys in `~/.devdeck/agentlog.env`, keeping every other line.
pub fn save_env(pairs: &[(&str, &str)]) -> Result<String, String> {
    for (k, v) in pairs {
        if v.contains('\n') || v.contains('\r') || k.is_empty() {
            return Err(format!("Invalid value for {k}"));
        }
    }
    let dst = crate::config::agentlog_env_file();
    let existing = std::fs::read_to_string(&dst).unwrap_or_default();
    let mut lines: Vec<String> = existing.lines().map(String::from).collect();
    for (k, v) in pairs.iter().filter(|(_, v)| !v.trim().is_empty()) {
        let line = format!("{k}={}", v.trim());
        let prefix = format!("{k}=");
        match lines.iter().position(|l| l.trim_start().starts_with(&prefix)) {
            Some(i) => lines[i] = line,
            None => lines.push(line),
        }
    }
    write_private(&dst, &(lines.join("\n") + "\n"))?;
    Ok(format!("Saved {}", dst.display()))
}

fn write_private(dst: &Path, text: &str) -> Result<(), String> {
    if let Some(d) = dst.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let tmp = dst.with_extension("env.tmp");
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    set_mode(&tmp, 0o600)?;
    std::fs::rename(&tmp, dst).map_err(|e| e.to_string())
}

/* ── Status ────────────────────────────────────────────────────────────── */

#[derive(Debug, Clone, Default)]
pub struct IntegrationStatus {
    pub bundled: bool,
    pub shim: Option<PathBuf>,
    pub shim_error: Option<String>,
    pub env_file: bool,
    pub checkout_env: bool,
    pub hooks_via_shim: usize,
    pub hooks_total: usize,
    pub mcp_via_shim: bool,
    pub mcp_overrides: Vec<String>,
}

impl IntegrationStatus {
    pub fn complete(&self) -> bool {
        self.env_file && self.hooks_via_shim == HOOKS.len() && self.mcp_via_shim && self.mcp_overrides.is_empty()
    }
}

fn settings_path() -> PathBuf {
    home().join(".claude/settings.json")
}

fn claude_json_path() -> PathBuf {
    home().join(".claude.json")
}

pub fn status() -> IntegrationStatus {
    let (shim, shim_error) = match ensure_shim() {
        Ok(s) => (s, None),
        Err(e) => (None, Some(e)),
    };
    let mut st = IntegrationStatus {
        bundled: crate::config::bundle_resources().is_some(),
        shim,
        shim_error,
        env_file: crate::config::agentlog_env_file().is_file(),
        checkout_env: crate::agentlog::checkout_dir().join(".env").is_file(),
        ..Default::default()
    };
    let shim_str = shim_path().to_string_lossy().to_string();
    if let Some(v) = std::fs::read_to_string(settings_path()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
        for cmd in hook_commands(&v) {
            if HOOKS.iter().any(|(_, s)| cmd.contains(s)) {
                st.hooks_total += 1;
                if cmd.contains(&shim_str) {
                    st.hooks_via_shim += 1;
                }
            }
        }
    }
    if let Some(v) = read_claude_json() {
        st.mcp_via_shim = v
            .pointer(&format!("/mcpServers/{MCP_NAME}/command"))
            .and_then(Value::as_str)
            .map(|c| c == shim_str)
            .unwrap_or(false);
        st.mcp_overrides = project_mcp_overrides(&v);
    }
    st
}

/// Every hook command string in a settings document.
fn hook_commands(v: &Value) -> Vec<String> {
    let mut out = vec![];
    let Some(events) = v.get("hooks").and_then(Value::as_object) else { return out };
    for groups in events.values() {
        for g in groups.as_array().into_iter().flatten() {
            for h in g.get("hooks").and_then(Value::as_array).into_iter().flatten() {
                if let Some(c) = h.get("command").and_then(Value::as_str) {
                    out.push(c.to_string());
                }
            }
        }
    }
    out
}

fn read_claude_json() -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(claude_json_path()).ok()?).ok()
}

/// Projects whose own `agent-log-db` MCP entry shadows the user-scope one.
fn project_mcp_overrides(v: &Value) -> Vec<String> {
    v.get("projects")
        .and_then(Value::as_object)
        .map(|projects| {
            projects
                .iter()
                .filter(|(_, p)| p.pointer(&format!("/mcpServers/{MCP_NAME}")).is_some())
                .map(|(path, _)| path.clone())
                .collect()
        })
        .unwrap_or_default()
}

/* ── Install ───────────────────────────────────────────────────────────── */

fn hook_command(shim: &str, script: &str) -> String {
    let exe = if shim.contains(' ') { sh_quote(shim) } else { shim.to_string() };
    format!("{exe} scripts/{script}")
}

/// Point Claude Code's agent-log hooks and MCP server at the launcher.
pub fn install() -> Result<String, String> {
    let shim = ensure_shim()?.ok_or("Only a release build of DevDeck bundles agent-log; this one runs from source.")?;
    if !crate::config::agentlog_env_file().is_file() {
        return Err("Save or import the agent-log secrets first (~/.devdeck/agentlog.env).".into());
    }
    let shim = shim.to_string_lossy().to_string();
    let mut notes = vec![install_hooks(&shim)?];
    notes.push(install_mcp(&shim)?);
    Ok(notes.join("\n"))
}

/// Rewrite existing agent-log hook commands in place (as text, so the file's
/// formatting and key order survive), and append any that are missing.
fn install_hooks(shim: &str) -> Result<String, String> {
    let link = settings_path();
    // Write through a symlink (dotfiles repos) rather than replacing it.
    let real = link.canonicalize().unwrap_or_else(|_| link.clone());
    let original = match std::fs::read_to_string(&real) {
        Ok(t) => t,
        Err(_) => "{}".to_string(),
    };
    let mut v: Value = serde_json::from_str(&original).map_err(|e| format!("{} is not valid JSON: {e}", real.display()))?;

    let mut text = original.clone();
    let mut rewritten = 0usize;
    for cmd in hook_commands(&v) {
        let Some((_, script)) = HOOKS.iter().find(|(_, s)| cmd.contains(&format!("scripts/{s}"))) else { continue };
        let new = hook_command(shim, script);
        if cmd == new {
            continue;
        }
        let from = serde_json::to_string(&cmd).map_err(|e| e.to_string())?;
        let to = serde_json::to_string(&new).map_err(|e| e.to_string())?;
        if text.contains(&from) {
            text = text.replace(&from, &to);
            rewritten += 1;
        } else {
            return Err(format!("Could not find the hook command {from} verbatim in settings.json; edit it by hand."));
        }
    }
    v = serde_json::from_str(&text).map_err(|e| format!("rewrite produced invalid JSON: {e}"))?;

    // Hooks set up in settings.local.json count too — don't run one twice.
    let local = std::fs::read_to_string(home().join(".claude/settings.local.json")).unwrap_or_default();
    let present: Vec<String> = hook_commands(&v);
    let missing: Vec<(&str, &str)> = HOOKS
        .iter()
        .copied()
        .filter(|(_, s)| !present.iter().any(|c| c.contains(s)) && !local.contains(s))
        .collect();
    if !missing.is_empty() {
        let obj = v.as_object_mut().ok_or("settings.json is not a JSON object")?;
        let hooks = obj.entry("hooks").or_insert_with(|| Value::Object(Default::default()));
        let hooks = hooks.as_object_mut().ok_or("\"hooks\" in settings.json is not an object")?;
        for (event, script) in &missing {
            let groups = hooks.entry(event.to_string()).or_insert_with(|| Value::Array(vec![]));
            let groups = groups.as_array_mut().ok_or_else(|| format!("hooks.{event} is not an array"))?;
            groups.push(serde_json::json!({
                "hooks": [{ "type": "command", "command": hook_command(shim, script) }]
            }));
        }
        // Appending means re-serialising; serde_json sorts keys. The backup
        // keeps the original layout.
        text = serde_json::to_string_pretty(&v).map_err(|e| e.to_string())? + "\n";
    }

    if rewritten == 0 && missing.is_empty() {
        return Ok("Hooks already use the launcher.".into());
    }

    // Back up, then replace atomically — unless Claude Code wrote the file
    // while we were working, in which case start over rather than clobber it.
    if real.exists() {
        let backup = real.with_extension("json.devdeck-bak");
        std::fs::write(&backup, &original).map_err(|e| format!("backup failed: {e}"))?;
    }
    let current = std::fs::read_to_string(&real).unwrap_or_else(|_| "{}".into());
    if current != original {
        return Err("settings.json changed while installing (Claude Code may have written it). Try again.".into());
    }
    let dir = real.parent().ok_or("settings.json has no parent directory")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!(".settings.json.devdeck-{}", std::process::id()));
    std::fs::write(&tmp, &text).map_err(|e| e.to_string())?;
    if let Ok(meta) = std::fs::metadata(&real) {
        let _ = std::fs::set_permissions(&tmp, meta.permissions());
    }
    std::fs::rename(&tmp, &real).map_err(|e| e.to_string())?;

    Ok(format!(
        "Hooks: {rewritten} rewritten, {} added in {} (backup: settings.json.devdeck-bak). New Claude Code sessions pick them up.",
        missing.len(),
        real.display()
    ))
}

/// Register the MCP server at user scope via the `claude` CLI rather than
/// editing `~/.claude.json`, which Claude Code rewrites constantly.
fn install_mcp(shim: &str) -> Result<String, String> {
    let existing = read_claude_json();
    let old = existing.as_ref().and_then(|v| v.pointer(&format!("/mcpServers/{MCP_NAME}")).cloned());
    if old.as_ref().and_then(|o| o.get("command")).and_then(Value::as_str) == Some(shim) {
        return Ok("MCP server already uses the launcher.".into());
    }
    let mut cfg = serde_json::json!({ "type": "stdio", "command": shim, "args": ["dist/server.js"] });
    if let Some(env) = old.as_ref().and_then(|o| o.get("env")).filter(|e| e.is_object()) {
        cfg["env"] = env.clone();
    }
    let cfg = cfg.to_string();
    let cwd = home();
    let claude = find_claude().ok_or("Could not find the `claude` CLI on your PATH.")?;
    let run = |args: &[&str]| crate::exec::run(&claude, args, &cwd, Default::default());

    if old.is_some() {
        let r = run(&["mcp", "remove", "-s", "user", MCP_NAME]);
        if !r.ok {
            return Err(r.err_text("claude mcp remove failed"));
        }
    }
    let r = run(&["mcp", "add-json", "-s", "user", MCP_NAME, cfg.as_str()]);
    if !r.ok {
        let mut msg = r.err_text("claude mcp add-json failed");
        if let Some(o) = &old {
            let old_json = o.to_string();
            let restore = run(&["mcp", "add-json", "-s", "user", MCP_NAME, old_json.as_str()]);
            msg.push_str(if restore.ok { " (previous entry restored)" } else { " — and restoring the previous entry failed too" });
        }
        return Err(msg);
    }
    let overrides = existing.as_ref().map(project_mcp_overrides).unwrap_or_default();
    let mut note = format!("MCP server {MCP_NAME} registered at user scope.");
    if !overrides.is_empty() {
        note.push_str(&format!(
            " Note: {} project(s) define their own {MCP_NAME} entry, which takes precedence there: {}",
            overrides.len(),
            overrides.join(", ")
        ));
    }
    Ok(note)
}

/// `claude` from the login-shell PATH or its usual install locations.
fn find_claude() -> Option<String> {
    let h = home();
    let mut dirs: Vec<PathBuf> = crate::config::login_path().split(':').map(PathBuf::from).collect();
    dirs.push(h.join(".claude/local"));
    dirs.push(h.join(".local/bin"));
    dirs.into_iter()
        .map(|d| d.join("claude"))
        .find(|p| p.is_file())
        .map(|p| p.to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(sh_quote("/a b/c"), "'/a b/c'");
        assert_eq!(sh_quote("it's"), "'it'\\''s'");
        assert_eq!(hook_command("/x/agentlog-node", "stop-hook.mjs"), "/x/agentlog-node scripts/stop-hook.mjs");
        assert_eq!(hook_command("/x y/agentlog-node", "stop-hook.mjs"), "'/x y/agentlog-node' scripts/stop-hook.mjs");
    }

    #[test]
    fn finds_hook_commands() {
        let v: Value = serde_json::from_str(
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"node a/scripts/stop-hook.mjs"}]}],
                "SessionStart":[{"matcher":"x","hooks":[{"type":"command","command":"echo hi"}]}]}}"#,
        )
        .unwrap();
        let mut c = hook_commands(&v);
        c.sort();
        assert_eq!(c, vec!["echo hi".to_string(), "node a/scripts/stop-hook.mjs".to_string()]);
    }

    #[test]
    fn shim_is_posix_and_quoted() {
        let t = shim_text(Path::new("/Apps/Dev Deck.app/Contents/Resources"), Path::new("/h/.devdeck/agentlog.env"));
        assert!(t.starts_with("#!/bin/sh\n"));
        assert!(t.contains("RES='/Apps/Dev Deck.app/Contents/Resources'"));
        assert!(!t.contains("${@:"), "bash-only syntax");
    }
}
