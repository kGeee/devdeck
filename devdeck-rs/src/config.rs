//! Persistent configuration and data locations.
//!
//! Everything DevDeck keeps lives under one data directory (`~/.devdeck` by
//! default, `DEVDECK_HOME` to override):
//!
//!   projects.json   manually added project paths, port overrides, scan root
//!   agents/         archived agent sessions (one JSON file per run)
//!   design/         cached design graphs (one JSON file per project)
//!
//! The on-disk shapes match the Next.js DevDeck's `.devdeck/` folder exactly,
//! so `migrate_legacy` can copy an existing one across and everything — agent
//! history included — carries over.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::util::{home, resolve_input};

pub fn data_dir() -> PathBuf {
    if let Ok(p) = std::env::var("DEVDECK_HOME") {
        return resolve_input(&p);
    }
    home().join(".devdeck")
}

fn store_path() -> PathBuf {
    if let Ok(p) = std::env::var("DEVDECK_CONFIG") {
        return resolve_input(&p);
    }
    data_dir().join("projects.json")
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Store {
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub ports: BTreeMap<String, u16>,
    /// Directory whose immediate children are scanned for projects. Not in
    /// the legacy format (the web app used its own parent directory).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
}

pub fn read_store() -> Store {
    std::fs::read_to_string(store_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn write_store(store: &Store) -> Result<(), String> {
    let file = store_path();
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(store).map_err(|e| e.to_string())? + "\n";
    std::fs::write(&file, text).map_err(|e| e.to_string())
}

/// Root directory scanned for projects: DEVDECK_ROOT, then the saved setting,
/// then `~/dev`.
pub fn scan_root() -> PathBuf {
    if let Ok(p) = std::env::var("DEVDECK_ROOT") {
        return resolve_input(&p);
    }
    if let Some(r) = read_store().root {
        return resolve_input(&r);
    }
    home().join("dev")
}

pub fn set_scan_root(input: &str) -> Result<PathBuf, String> {
    let resolved = resolve_input(input);
    if !resolved.is_dir() {
        return Err(format!("Not a directory: {}", resolved.display()));
    }
    let mut s = read_store();
    s.root = Some(resolved.to_string_lossy().to_string());
    write_store(&s)?;
    Ok(resolved)
}

/// Validate and persist a manual project path.
pub fn add_manual_path(input: &str) -> Result<String, String> {
    if input.trim().is_empty() {
        return Err("Path is required".into());
    }
    let resolved = resolve_input(input);
    let meta = std::fs::metadata(&resolved)
        .map_err(|_| format!("Path does not exist: {}", resolved.display()))?;
    if !meta.is_dir() {
        return Err(format!("Not a directory: {}", resolved.display()));
    }
    let resolved = resolved.to_string_lossy().to_string();
    let mut s = read_store();
    if !s.paths.contains(&resolved) {
        s.paths.push(resolved.clone());
        write_store(&s)?;
    }
    Ok(resolved)
}

/// Remove a manual project by absolute path or directory name.
pub fn remove_manual_path(target: &str) -> Result<bool, String> {
    let mut s = read_store();
    let before = s.paths.len();
    s.paths
        .retain(|p| p != target && crate::util::basename(p) != target);
    if s.paths.len() == before {
        return Ok(false);
    }
    write_store(&s)?;
    Ok(true)
}

/// Set (or clear with None) the dev port for a project.
pub fn set_port_override(name: &str, port: Option<u16>) -> Result<(), String> {
    if port == Some(0) {
        return Err("Port must be an integer between 1 and 65535".into());
    }
    let mut s = read_store();
    match port {
        Some(p) => {
            s.ports.insert(name.to_string(), p);
        }
        None => {
            s.ports.remove(name);
        }
    }
    write_store(&s)
}

/* ── Bundled runtime ──────────────────────────────────────────────────── */

/// `DevDeck.app/Contents/Resources` when running from a release bundle that
/// ships its own Node runtime, else None (a `cargo run` build, or the plain
/// icon-only bundle from `bundle-macos.sh`).
pub fn bundle_resources() -> Option<PathBuf> {
    static R: OnceLock<Option<PathBuf>> = OnceLock::new();
    R.get_or_init(|| {
        let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
        // …/DevDeck.app/Contents/MacOS/DevDeck → …/Contents/Resources
        let res = exe.parent()?.parent()?.join("Resources");
        res.join("runtime/node").is_file().then_some(res)
    })
    .clone()
}

/// The Node binary sidecars and the drainer run with: the bundled one when
/// there is one, else whatever `node` the login-shell PATH finds.
pub fn node_bin() -> String {
    bundle_resources()
        .map(|r| r.join("runtime/node").to_string_lossy().to_string())
        .unwrap_or_else(|| "node".into())
}

/// Secrets for the agent-log pipeline (Neon URLs, Anthropic key), kept out of
/// the app bundle so updates never touch them. KEY=VALUE, mode 0600.
pub fn agentlog_env_file() -> PathBuf {
    data_dir().join("agentlog.env")
}

/// Stable launchers Claude Code's hooks and MCP config point at, so moving or
/// updating the app does not break them.
pub fn bin_dir() -> PathBuf {
    data_dir().join("bin")
}

/* ── Legacy migration ─────────────────────────────────────────────────── */

/// Where the Next.js DevDeck kept its state.
pub fn legacy_dir() -> PathBuf {
    if let Ok(p) = std::env::var("DEVDECK_LEGACY_DIR") {
        return resolve_input(&p);
    }
    home().join("dev").join("projects").join(".devdeck")
}

/// On first launch, copy the web app's `.devdeck/` folder across so manual
/// projects, ports, agent history and design graphs carry over. Never
/// overwrites anything already present. Returns a note when it did something.
pub fn migrate_legacy() -> Option<String> {
    let src = legacy_dir();
    let dst = data_dir();
    if !src.is_dir() || dst.join("projects.json").exists() {
        return None;
    }
    let mut copied = 0usize;
    let _ = std::fs::create_dir_all(&dst);
    if copy_if_absent(&src.join("projects.json"), &dst.join("projects.json")) {
        copied += 1;
        // The web app scanned its own parent directory; keep that behaviour.
        let mut s = read_store();
        if s.root.is_none() {
            if let Some(parent) = src.parent().and_then(|p| p.parent()) {
                s.root = Some(parent.to_string_lossy().to_string());
                let _ = write_store(&s);
            }
        }
    }
    for sub in ["agents", "design"] {
        let from = src.join(sub);
        let to = dst.join(sub);
        if let Ok(entries) = std::fs::read_dir(&from) {
            let _ = std::fs::create_dir_all(&to);
            for e in entries.flatten() {
                if copy_if_absent(&e.path(), &to.join(e.file_name())) {
                    copied += 1;
                }
            }
        }
    }
    (copied > 0).then(|| format!("Imported {copied} files from {}", src.display()))
}

fn copy_if_absent(from: &Path, to: &Path) -> bool {
    from.is_file() && !to.exists() && std::fs::copy(from, to).is_ok()
}

/* ── PATH ─────────────────────────────────────────────────────────────── */

/// The PATH children are launched with.
///
/// A macOS app started from Finder or the Dock inherits launchd's minimal
/// PATH (/usr/bin:/bin:/usr/sbin:/sbin), so npm, gh, claude and friends would
/// all be "not installed". We ask the user's login shell for its PATH once and
/// add the usual install locations on top.
pub fn login_path() -> &'static str {
    static PATH: OnceLock<String> = OnceLock::new();
    PATH.get_or_init(|| {
        let mut parts: Vec<String> = Vec::new();
        let mut push = |p: String| {
            if !p.is_empty() && !parts.contains(&p) {
                parts.push(p);
            }
        };

        if let Some(shell_path) = shell_path() {
            for p in shell_path.split(':') {
                push(p.trim().to_string());
            }
        }
        if let Ok(cur) = std::env::var("PATH") {
            for p in cur.split(':') {
                push(p.to_string());
            }
        }
        let h = home();
        for extra in [
            "/opt/homebrew/bin",
            "/opt/homebrew/sbin",
            "/usr/local/bin",
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/sbin",
        ] {
            push(extra.to_string());
        }
        for rel in [".cargo/bin", ".bun/bin", ".npm-global/bin", ".local/bin", ".volta/bin"] {
            push(h.join(rel).to_string_lossy().to_string());
        }
        parts.join(":")
    })
}

/// PATH as the user's interactive login shell sees it — nvm, volta, bun and
/// friends usually hook in from .zshrc, which only interactive shells read.
/// The value is fenced with a marker because rc files may print banners, and
/// the shell gets a few seconds before we give up on it.
fn shell_path() -> Option<String> {
    use std::io::Read;
    use wait_timeout::ChildExt;
    const MARK: &str = "__DEVDECK_PATH__";
    let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/zsh".into());
    for flags in ["-ilc", "-lc"] {
        let mut child = std::process::Command::new(&shell)
            .arg(flags)
            .arg(format!("printf '\\n{MARK}%s{MARK}\\n' \"$PATH\""))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        let mut out = child.stdout.take()?;
        let reader = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = out.read_to_string(&mut s);
            s
        });
        match child.wait_timeout(std::time::Duration::from_secs(4)) {
            Ok(Some(_)) => {}
            _ => {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        let text = reader.join().unwrap_or_default();
        if let Some(start) = text.find(MARK) {
            let rest = &text[start + MARK.len()..];
            if let Some(end) = rest.find(MARK) {
                return Some(rest[..end].to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_login_shell_path() {
        let p = super::shell_path().expect("shell PATH");
        assert!(p.contains("/usr/bin"), "{p}");
        assert!(!super::login_path().is_empty());
    }
}
