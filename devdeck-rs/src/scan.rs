//! Project discovery: immediate sub-directories of the scan root, plus any
//! folders the user added by hand.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use crate::config;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageManager {
    Pnpm,
    Npm,
    Yarn,
    Bun,
}

impl PackageManager {
    pub fn bin(self) -> &'static str {
        match self {
            Self::Pnpm => "pnpm",
            Self::Npm => "npm",
            Self::Yarn => "yarn",
            Self::Bun => "bun",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProjectInfo {
    /// Directory name — the stable id.
    pub name: String,
    pub path: String,
    pub package_manager: Option<PackageManager>,
    pub scripts: BTreeMap<String, String>,
    /// The script run for "dev" (dev, start or serve).
    pub dev_script: Option<String>,
    pub declared_port: Option<u16>,
    pub port_override: Option<u16>,
    pub framework: Option<String>,
    pub runnable: bool,
    pub manual: bool,
}

impl ProjectInfo {
    pub fn pm(&self) -> &'static str {
        self.package_manager.unwrap_or(PackageManager::Npm).bin()
    }
}

const IGNORE: &[&str] = &["node_modules", ".git", ".next", "dist", "build", ".cache", ".turbo"];

fn detect_package_manager(dir: &Path) -> Option<PackageManager> {
    if dir.join("bun.lockb").exists() || dir.join("bun.lock").exists() {
        return Some(PackageManager::Bun);
    }
    if dir.join("pnpm-lock.yaml").exists() {
        return Some(PackageManager::Pnpm);
    }
    if dir.join("yarn.lock").exists() {
        return Some(PackageManager::Yarn);
    }
    if dir.join("package-lock.json").exists() {
        return Some(PackageManager::Npm);
    }
    None
}

/// Pull a port out of a dev script like "next dev -p 4000" or "vite --port 5000".
pub fn parse_port(command: &str) -> Option<u16> {
    static FLAG: OnceLock<Regex> = OnceLock::new();
    static ENV: OnceLock<Regex> = OnceLock::new();
    let flag = FLAG.get_or_init(|| Regex::new(r"(?:-p|--port)[=\s]+(\d{2,5})").unwrap());
    let env = ENV.get_or_init(|| Regex::new(r"PORT[=\s]+(\d{2,5})").unwrap());
    flag.captures(command)
        .or_else(|| env.captures(command))
        .and_then(|c| c[1].parse().ok())
}

fn guess_framework(command: &str, deps: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    let has = |w: &str| Regex::new(&format!(r"\b{w}\b")).map(|r| r.is_match(command)).unwrap_or(false);
    let dep = |d: &str| deps.contains_key(d);
    let f = if has("next") || dep("next") {
        "next"
    } else if has("vite") || dep("vite") {
        "vite"
    } else if has("astro") || dep("astro") {
        "astro"
    } else if has("remix") {
        "remix"
    } else if has("nuxt") || dep("nuxt") {
        "nuxt"
    } else if has("nest") {
        "nest"
    } else if Regex::new(r"\b(tsx|ts-node|nodemon|node)\b").unwrap().is_match(command) {
        "node"
    } else {
        return None;
    };
    Some(f.to_string())
}

fn read_project(dir: &Path, name: String, manual: bool) -> ProjectInfo {
    let mut base = ProjectInfo {
        name,
        path: dir.to_string_lossy().to_string(),
        package_manager: None,
        scripts: BTreeMap::new(),
        dev_script: None,
        declared_port: None,
        port_override: None,
        framework: None,
        runnable: false,
        manual,
    };

    let Ok(raw) = std::fs::read_to_string(dir.join("package.json")) else { return base };
    let Ok(pkg) = serde_json::from_str::<serde_json::Value>(&raw) else { return base };

    let scripts: BTreeMap<String, String> = pkg
        .get("scripts")
        .and_then(|s| s.as_object())
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();

    let mut deps = serde_json::Map::new();
    for key in ["dependencies", "devDependencies"] {
        if let Some(o) = pkg.get(key).and_then(|d| d.as_object()) {
            deps.extend(o.clone());
        }
    }

    let dev_script = ["dev", "start", "serve"]
        .iter()
        .find(|s| scripts.contains_key(**s))
        .map(|s| s.to_string());
    let dev_command = dev_script.as_ref().map(|s| scripts[s].clone()).unwrap_or_default();

    base.package_manager = detect_package_manager(dir);
    base.framework = guess_framework(&dev_command, &deps);
    base.declared_port = parse_port(&dev_command);
    base.runnable = dev_script.is_some();
    base.dev_script = dev_script;
    base.scripts = scripts;
    base
}

/// Scan the root for project directories and merge in manual ones.
pub fn scan_projects() -> Vec<ProjectInfo> {
    let root = config::scan_root();
    let store = config::read_store();

    let mut scanned = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&root) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || IGNORE.contains(&name.as_str()) {
                continue;
            }
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                scanned.push(read_project(&e.path(), name, false));
            }
        }
    }

    let manual: Vec<ProjectInfo> = store
        .paths
        .iter()
        .map(|p| read_project(Path::new(p), crate::util::basename(p), true))
        .collect();

    // De-duplicate by both path and name (name is the stable id). Scanned
    // projects come first so they win any collision.
    let mut seen_paths = HashSet::new();
    let mut seen_names = HashSet::new();
    let mut merged = Vec::new();
    for mut p in scanned.into_iter().chain(manual) {
        let key = crate::util::normalize(Path::new(&p.path));
        if !seen_paths.insert(key) || !seen_names.insert(p.name.clone()) {
            continue;
        }
        p.port_override = store.ports.get(&p.name).copied();
        merged.push(p);
    }

    merged.sort_by(|a, b| b.runnable.cmp(&a.runnable).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    merged
}

pub fn find_project(name: &str) -> Option<ProjectInfo> {
    scan_projects().into_iter().find(|p| p.name == name)
}

/// CLI args forwarded to a dev script to force it onto a port. Frameworks
/// that read PORT from the environment get no args.
pub fn dev_port_args(framework: Option<&str>, port: u16) -> Vec<String> {
    match framework {
        Some("next") => vec!["-p".into(), port.to_string()],
        Some("vite" | "astro" | "nuxt" | "remix") => vec!["--port".into(), port.to_string()],
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ports() {
        assert_eq!(parse_port("next dev -p 4000"), Some(4000));
        assert_eq!(parse_port("vite --port=5173"), Some(5173));
        assert_eq!(parse_port("PORT=3001 node x"), Some(3001));
        assert_eq!(parse_port("next dev"), None);
    }
}
