//! Structural ("design") graph of a project: what modules exist and what
//! imports what. Regex-based on purpose — import statements are regular
//! enough, and a full parse of a thousand-file project would need a real
//! toolchain and take orders of magnitude longer for the same picture.
//!
//! Graphs are cached on disk (camelCase JSON, the same shape the Next.js
//! DevDeck wrote) and rebuilt only on request.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;

use crate::util::{basename, dirname_rel, normalize_rel, now_ms};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileKind {
    Route,
    Api,
    Component,
    Lib,
    Hook,
    Style,
    Test,
    Config,
    Script,
    Type,
    Asset,
    Other,
}

impl FileKind {
    pub const ALL: [FileKind; 12] = [
        Self::Route, Self::Api, Self::Component, Self::Lib, Self::Hook, Self::Style,
        Self::Test, Self::Config, Self::Script, Self::Type, Self::Asset, Self::Other,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Route => "route",
            Self::Api => "api",
            Self::Component => "component",
            Self::Lib => "lib",
            Self::Hook => "hook",
            Self::Style => "style",
            Self::Test => "test",
            Self::Config => "config",
            Self::Script => "script",
            Self::Type => "type",
            Self::Asset => "asset",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    Ts,
    Js,
    Rust,
    Swift,
    Python,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesignFile {
    pub path: String,
    pub dir: String,
    pub kind: FileKind,
    pub lang: Lang,
    pub loc: usize,
    pub bytes: u64,
    pub imports: Vec<String>,
    pub externals: Vec<String>,
    pub symbols: Vec<String>,
    /// The leading doc comment — the single best signal for what a file is for.
    pub doc: Option<String>,
    pub fan_in: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesignEdge {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesignPackage {
    pub name: String,
    pub used: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesignStats {
    pub file_count: usize,
    pub loc: usize,
    pub edge_count: usize,
    pub orphans: usize,
    pub cycles: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesignGraph {
    pub project: String,
    pub built_at: i64,
    pub duration_ms: i64,
    pub root: String,
    pub files: Vec<DesignFile>,
    pub edges: Vec<DesignEdge>,
    pub packages: Vec<DesignPackage>,
    pub stats: DesignStats,
}

const IGNORED_DIRS: &[&str] = &[
    "node_modules", ".git", ".next", ".turbo", ".vercel", "dist", "build", "out", "coverage", ".cache", "vendor",
    "Pods", ".venv", "venv", "__pycache__", ".devdeck", ".expo", "DerivedData", "target",
];
const CODE_EXT: &[&str] = &["ts", "tsx", "js", "jsx", "mjs", "cjs", "rs"];
const OTHER_EXT: &[&str] = &["swift", "py", "css", "scss", "json", "md", "sql", "sh", "toml", "yml", "yaml"];
const MAX_FILES: usize = 6000;
const MAX_PARSE_BYTES: u64 = 512 * 1024;
const RESOLVE_EXT: &[&str] = &[".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs"];

fn ext_of(rel: &str) -> String {
    Path::new(rel).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn lang_of(ext: &str) -> Lang {
    match ext {
        "ts" | "tsx" => Lang::Ts,
        "js" | "jsx" | "mjs" | "cjs" => Lang::Js,
        "rs" => Lang::Rust,
        "swift" => Lang::Swift,
        "py" => Lang::Python,
        _ => Lang::Other,
    }
}

struct Res {
    test: Regex,
    dts: Regex,
    style: Regex,
    config: Regex,
    yaml: Regex,
    api_route: Regex,
    route: Regex,
    hook: Regex,
    asset: Regex,
    symbols: Vec<Regex>,
    rust_symbols: Regex,
    specifiers: Vec<Regex>,
    rust_mod: Regex,
    rust_use: Regex,
    block_doc: Regex,
    trailing_comma: Regex,
}

fn res() -> &'static Res {
    static R: OnceLock<Res> = OnceLock::new();
    R.get_or_init(|| Res {
        test: Regex::new(r"\.(test|spec)\.[a-z]+$").unwrap(),
        dts: Regex::new(r"\.d\.ts$").unwrap(),
        style: Regex::new(r"\.(css|scss|sass|less)$").unwrap(),
        config: Regex::new(r"^(next|vite|tailwind|postcss|eslint|drizzle|vitest|jest|babel|rollup|tsup|astro|nuxt|svelte|metro|expo)\.").unwrap(),
        yaml: Regex::new(r"\.(toml|yml|yaml)$").unwrap(),
        api_route: Regex::new(r"^route\.[a-z]+$").unwrap(),
        route: Regex::new(r"^(page|layout|template|loading|error|not-found|route)\.[a-z]+$").unwrap(),
        hook: Regex::new(r"^use[A-Z]").unwrap(),
        asset: Regex::new(r"\.(png|jpg|jpeg|svg|gif|webp|ico|woff2?|ttf)$").unwrap(),
        symbols: vec![
            Regex::new(r"\bexport\s+(?:async\s+)?function\s+([A-Za-z_$][\w$]*)").unwrap(),
            Regex::new(r"\bexport\s+(?:const|let|var)\s+([A-Za-z_$][\w$]*)").unwrap(),
            Regex::new(r"\bexport\s+class\s+([A-Za-z_$][\w$]*)").unwrap(),
            Regex::new(r"\bexport\s+(?:interface|type|enum)\s+([A-Za-z_$][\w$]*)").unwrap(),
            Regex::new(r"\bexport\s+default\s+(?:async\s+)?function\s+([A-Za-z_$][\w$]*)").unwrap(),
        ],
        rust_symbols: Regex::new(r"(?m)^\s*pub(?:\([^)]*\))?\s+(?:async\s+)?(?:unsafe\s+)?(?:fn|struct|enum|trait|type|const|static|mod)\s+([A-Za-z_][A-Za-z0-9_]*)").unwrap(),
        specifiers: vec![
            Regex::new(r#"\bfrom\s*["']([^"']+)["']"#).unwrap(),
            Regex::new(r#"(?m)^\s*import\s+["']([^"']+)["']"#).unwrap(),
            Regex::new(r#"\bimport\s*\(\s*["']([^"']+)["']"#).unwrap(),
            Regex::new(r#"\brequire\s*\(\s*["']([^"']+)["']"#).unwrap(),
        ],
        rust_mod: Regex::new(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([a-z_][a-z0-9_]*)\s*;").unwrap(),
        rust_use: Regex::new(r"(?m)^\s*(?:pub\s+)?use\s+([a-zA-Z_][a-zA-Z0-9_]*)::").unwrap(),
        block_doc: Regex::new(r"(?s)/\*\*?(.*?)\*/").unwrap(),
        trailing_comma: Regex::new(r",(\s*[}\]])").unwrap(),
    })
}

/// Role of a file from its path, most specific first.
fn kind_of(rel: &str) -> FileKind {
    let r = res();
    let p = rel.to_lowercase();
    let base = basename(&p);
    let orig_base = basename(rel);
    if r.test.is_match(&base) || p.contains("__tests__/") || p.starts_with("tests/") {
        return FileKind::Test;
    }
    if r.dts.is_match(&base) || base == "types.ts" || base == "types.rs" || p.contains("/types/") {
        return FileKind::Type;
    }
    if r.style.is_match(&base) {
        return FileKind::Style;
    }
    if r.config.is_match(&base) || base == "tsconfig.json" || base == "package.json" || r.yaml.is_match(&base) {
        return FileKind::Config;
    }
    if p.contains("/api/") && r.api_route.is_match(&base) {
        return FileKind::Api;
    }
    if r.route.is_match(&base) || p.starts_with("app/") || p.contains("/app/") || p.starts_with("pages/") {
        return FileKind::Route;
    }
    if p.starts_with("components/") || p.contains("/components/") || p.contains("/ui/") {
        return FileKind::Component;
    }
    if r.hook.is_match(&orig_base) || p.contains("/hooks/") {
        return FileKind::Hook;
    }
    if p.starts_with("scripts/") || p.contains("/scripts/") {
        return FileKind::Script;
    }
    if p.starts_with("lib/") || p.contains("/lib/") || p.starts_with("src/") {
        return FileKind::Lib;
    }
    if r.asset.is_match(&base) {
        return FileKind::Asset;
    }
    FileKind::Other
}

fn extract_symbols(src: &str, lang: Lang) -> Vec<String> {
    let r = res();
    let mut names: Vec<String> = Vec::new();
    let pats: Vec<&Regex> = if lang == Lang::Rust { vec![&r.rust_symbols] } else { r.symbols.iter().collect() };
    for re in pats {
        for c in re.captures_iter(src) {
            let n = c[1].to_string();
            if !names.contains(&n) {
                names.push(n);
            }
        }
    }
    names.truncate(60);
    names
}

/// The leading doc comment, flattened. Only a comment at the top counts —
/// one further down describes a function, not the file.
fn extract_doc(src: &str, lang: Lang) -> Option<String> {
    // Box-drawing dividers ("── Section ──") carry no meaning for search.
    let head: String = src.chars().take(4000).filter(|c| !('\u{2500}'..='\u{257f}').contains(c)).collect();
    if lang == Lang::Rust {
        let lines: Vec<String> = head
            .lines()
            .take_while(|l| l.trim_start().starts_with("//!") || l.trim().is_empty())
            .filter_map(|l| l.trim_start().strip_prefix("//!").map(|s| s.trim().to_string()))
            .collect();
        let j = lines.join(" ").trim().to_string();
        return (j.len() > 12).then(|| j.chars().take(400).collect());
    }
    match res().block_doc.captures(&head) {
        Some(c) => {
            let start = c.get(0).unwrap().start();
            if start > 400 {
                return None;
            }
            let text = c[1]
                .lines()
                .map(|l| l.trim().trim_start_matches('*').trim().to_string())
                .filter(|l| !l.is_empty() && !l.starts_with('@'))
                .collect::<Vec<_>>()
                .join(" ");
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            (text.len() > 12).then(|| text.chars().take(400).collect())
        }
        None => {
            let mut lines = Vec::new();
            for line in head.lines().take(12) {
                let t = line.trim();
                if let Some(rest) = t.strip_prefix("//") {
                    lines.push(rest.trim_start_matches('/').trim().to_string());
                } else if !lines.is_empty() || !t.is_empty() {
                    break;
                }
            }
            let j = lines.join(" ").trim().to_string();
            (j.len() > 12).then(|| j.chars().take(400).collect())
        }
    }
}

fn extract_specifiers(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    for re in &res().specifiers {
        for c in re.captures_iter(src) {
            out.push(c[1].to_string());
        }
    }
    out
}

/// Strip JSONC comments without touching string contents ("@/*" inside a
/// string must not open a block comment).
fn strip_json_comments(raw: &str) -> String {
    let b: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let (mut in_str, mut in_line, mut in_block) = (false, false, false);
    let mut i = 0;
    while i < b.len() {
        let ch = b[i];
        let next = b.get(i + 1).copied();
        if in_line {
            if ch == '\n' {
                in_line = false;
                out.push(ch);
            }
        } else if in_block {
            if ch == '*' && next == Some('/') {
                in_block = false;
                i += 1;
            }
        } else if in_str {
            out.push(ch);
            if ch == '\\' {
                if let Some(n) = next {
                    out.push(n);
                    i += 1;
                }
            } else if ch == '"' {
                in_str = false;
            }
        } else if ch == '"' {
            in_str = true;
            out.push(ch);
        } else if ch == '/' && next == Some('/') {
            in_line = true;
            i += 1;
        } else if ch == '/' && next == Some('*') {
            in_block = true;
            i += 1;
        } else {
            out.push(ch);
        }
        i += 1;
    }
    out
}

struct AliasScope {
    dir: String,
    map: Vec<(String, Vec<String>)>,
    base_url: String,
}

fn read_alias_scopes(root: &Path, walked: &[Walked]) -> Vec<AliasScope> {
    let mut scopes = Vec::new();
    for w in walked {
        let b = basename(&w.rel);
        if b != "tsconfig.json" && b != "jsconfig.json" {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(root.join(&w.rel)) else { continue };
        let stripped = strip_json_comments(&raw);
        let stripped = res().trailing_comma.replace_all(&stripped, "$1");
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&stripped) else { continue };
        let opts = v.get("compilerOptions").cloned().unwrap_or_default();
        let base_url = opts.get("baseUrl").and_then(|b| b.as_str()).unwrap_or("").to_string();
        let mut map = Vec::new();
        if let Some(paths) = opts.get("paths").and_then(|p| p.as_object()) {
            for (pat, targets) in paths {
                if let Some(arr) = targets.as_array() {
                    map.push((
                        pat.trim_end_matches('*').to_string(),
                        arr.iter().filter_map(|t| t.as_str()).map(|t| t.trim_end_matches('*').to_string()).collect(),
                    ));
                }
            }
        }
        if map.is_empty() {
            continue;
        }
        scopes.push(AliasScope { dir: dirname_rel(&w.rel), map, base_url });
    }
    // Deepest first, so web/ sees web/tsconfig.json before the root's.
    scopes.sort_by_key(|s| std::cmp::Reverse(if s.dir.is_empty() { 0 } else { s.dir.split('/').count() }));
    scopes
}

struct Walked {
    rel: String,
    abs: PathBuf,
    bytes: u64,
}

fn walk(root: &Path) -> (Vec<Walked>, bool) {
    let mut files = Vec::new();
    let mut queue = VecDeque::from([root.to_path_buf()]);
    while let Some(dir) = queue.pop_front() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            if files.len() >= MAX_FILES {
                return (files, true);
            }
            let name = e.file_name().to_string_lossy().to_string();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if !IGNORED_DIRS.contains(&name.as_str()) && !name.starts_with('.') {
                    queue.push_back(e.path());
                }
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let ext = ext_of(&name);
            if !CODE_EXT.contains(&ext.as_str()) && !OTHER_EXT.contains(&ext.as_str()) {
                continue;
            }
            let bytes = e.metadata().map(|m| m.len()).unwrap_or(0);
            let abs = e.path();
            let rel = abs.strip_prefix(root).unwrap_or(&abs).to_string_lossy().replace('\\', "/");
            files.push(Walked { rel, abs, bytes });
        }
    }
    (files, false)
}

fn match_candidate(base: &str, known: &HashSet<String>) -> Option<String> {
    let n = base.trim_start_matches("./").to_string();
    if known.contains(&n) {
        return Some(n);
    }
    for e in RESOLVE_EXT {
        let c = format!("{n}{e}");
        if known.contains(&c) {
            return Some(c);
        }
    }
    for e in RESOLVE_EXT {
        let c = if n.is_empty() { format!("index{e}") } else { format!("{n}/index{e}") };
        if known.contains(&c) {
            return Some(c);
        }
    }
    None
}

fn resolve_spec(spec: &str, from: &str, known: &HashSet<String>, scopes: &[AliasScope]) -> Option<String> {
    if !spec.starts_with('.') {
        for s in scopes {
            if !s.dir.is_empty() && !from.starts_with(&format!("{}/", s.dir)) {
                continue;
            }
            for (prefix, targets) in &s.map {
                if prefix.is_empty() || !spec.starts_with(prefix.as_str()) {
                    continue;
                }
                let rest = &spec[prefix.len()..];
                for t in targets {
                    let cand = normalize_rel(&[s.dir.as_str(), s.base_url.as_str(), t.as_str(), rest].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join("/"));
                    if let Some(hit) = match_candidate(&cand, known) {
                        return Some(hit);
                    }
                }
            }
        }
        return None;
    }
    let dir = dirname_rel(from);
    let target = normalize_rel(&if dir.is_empty() { spec.to_string() } else { format!("{dir}/{spec}") });
    if target.starts_with("..") {
        return None;
    }
    match_candidate(&target, known)
}

/// Rust: `mod x;` resolves to x.rs or x/mod.rs beside the file (or inside its
/// module directory); `use crate::a::b` resolves from the crate root.
fn rust_imports(src: &str, from: &str, known: &HashSet<String>) -> (Vec<String>, Vec<String>) {
    let r = res();
    let dir = dirname_rel(from);
    let stem = Path::new(from).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let mod_dir = if matches!(stem.as_str(), "mod" | "lib" | "main") {
        dir.clone()
    } else if dir.is_empty() {
        stem.clone()
    } else {
        format!("{dir}/{stem}")
    };
    let join = |d: &str, f: &str| if d.is_empty() { f.to_string() } else { format!("{d}/{f}") };
    let mut imports = Vec::new();
    for c in r.rust_mod.captures_iter(src) {
        let m = &c[1];
        for cand in [join(&mod_dir, &format!("{m}.rs")), join(&mod_dir, &format!("{m}/mod.rs"))] {
            if known.contains(&cand) && !imports.contains(&cand) {
                imports.push(cand);
                break;
            }
        }
    }
    let mut externals = Vec::new();
    let std_crates = ["std", "core", "alloc", "crate", "self", "super"];
    for c in r.rust_use.captures_iter(src) {
        let k = c[1].to_string();
        if !std_crates.contains(&k.as_str()) && !externals.contains(&k) {
            externals.push(k);
        }
    }
    (imports, externals)
}

/// Regex extraction also catches `from ","`-style noise; keep only strings
/// that could be a package specifier.
fn valid_package(spec: &str) -> bool {
    let first = spec.chars().next().unwrap_or(' ');
    (first.is_ascii_lowercase() || first == '@' || first.is_ascii_digit())
        && spec.chars().all(|c| c.is_ascii_alphanumeric() || "@/._:-".contains(c))
}

fn package_of(spec: &str) -> String {
    let parts: Vec<&str> = spec.split('/').collect();
    if spec.starts_with('@') && parts.len() >= 2 {
        format!("{}/{}", parts[0], parts[1])
    } else {
        parts[0].to_string()
    }
}

/// Strongly-connected groups larger than one node (iterative Tarjan).
fn count_cycles(files: &[DesignFile]) -> usize {
    let index: HashMap<&str, usize> = files.iter().enumerate().map(|(i, f)| (f.path.as_str(), i)).collect();
    let adj: Vec<Vec<usize>> = files.iter().map(|f| f.imports.iter().filter_map(|t| index.get(t.as_str()).copied()).collect()).collect();
    let n = files.len();
    let (mut idx, mut low, mut on) = (vec![usize::MAX; n], vec![0; n], vec![false; n]);
    let mut stack = Vec::new();
    let (mut counter, mut cycles) = (0, 0);
    for start in 0..n {
        if idx[start] != usize::MAX {
            continue;
        }
        let mut work: Vec<(usize, usize)> = vec![(start, 0)];
        while let Some(&mut (v, ref mut e)) = work.last_mut() {
            if *e == 0 && idx[v] == usize::MAX {
                idx[v] = counter;
                low[v] = counter;
                counter += 1;
                stack.push(v);
                on[v] = true;
            }
            let mut recursed = false;
            while *e < adj[v].len() {
                let w = adj[v][*e];
                *e += 1;
                if idx[w] == usize::MAX {
                    work.push((w, 0));
                    recursed = true;
                    break;
                }
                if on[w] {
                    low[v] = low[v].min(idx[w]);
                }
            }
            if recursed {
                continue;
            }
            if low[v] == idx[v] {
                let mut size = 0;
                while let Some(w) = stack.pop() {
                    on[w] = false;
                    size += 1;
                    if w == v {
                        break;
                    }
                }
                if size > 1 {
                    cycles += 1;
                }
            }
            work.pop();
            if let Some(&(parent, _)) = work.last() {
                low[parent] = low[parent].min(low[v]);
            }
        }
    }
    cycles
}

pub fn build(project: &str, root: &str) -> DesignGraph {
    let started = Instant::now();
    let root_p = Path::new(root);
    let (walked, truncated) = walk(root_p);
    let scopes = read_alias_scopes(root_p, &walked);
    let known: HashSet<String> = walked.iter().map(|w| w.rel.clone()).collect();

    let mut files = Vec::with_capacity(walked.len());
    let mut edges = Vec::new();
    let mut pkg_use: HashMap<String, usize> = HashMap::new();

    for w in &walked {
        let ext = ext_of(&w.rel);
        let lang = lang_of(&ext);
        let parseable = CODE_EXT.contains(&ext.as_str()) && w.bytes <= MAX_PARSE_BYTES;
        let src = if parseable { std::fs::read_to_string(&w.abs).unwrap_or_default() } else { String::new() };

        let mut imports: Vec<String> = Vec::new();
        let mut externals: Vec<String> = Vec::new();
        if !src.is_empty() {
            if lang == Lang::Rust {
                let (i, e) = rust_imports(&src, &w.rel, &known);
                imports = i;
                externals = e;
            } else {
                for spec in extract_specifiers(&src) {
                    match resolve_spec(&spec, &w.rel, &known, &scopes) {
                        Some(r) if r != w.rel => {
                            if !imports.contains(&r) {
                                imports.push(r);
                            }
                        }
                        Some(_) => {}
                        None if !spec.starts_with('.') && valid_package(&spec) => {
                            let p = package_of(&spec);
                            if !externals.contains(&p) {
                                externals.push(p);
                            }
                        }
                        None => {}
                    }
                }
            }
        }
        for p in &externals {
            *pkg_use.entry(p.clone()).or_default() += 1;
        }
        for t in &imports {
            edges.push(DesignEdge { from: w.rel.clone(), to: t.clone() });
        }
        files.push(DesignFile {
            path: w.rel.clone(),
            dir: dirname_rel(&w.rel),
            kind: kind_of(&w.rel),
            lang,
            loc: if src.is_empty() { 0 } else { src.split('\n').count() },
            bytes: w.bytes,
            imports,
            externals,
            symbols: if src.is_empty() { vec![] } else { extract_symbols(&src, lang) },
            doc: if src.is_empty() { None } else { extract_doc(&src, lang) },
            fan_in: 0,
        });
    }

    let pos: HashMap<String, usize> = files.iter().enumerate().map(|(i, f)| (f.path.clone(), i)).collect();
    for e in &edges {
        if let Some(&i) = pos.get(&e.to) {
            files[i].fan_in += 1;
        }
    }
    let orphans = files.iter().filter(|f| f.fan_in == 0 && f.imports.is_empty() && f.lang != Lang::Other).count();
    let mut packages: Vec<DesignPackage> = pkg_use.into_iter().map(|(name, used)| DesignPackage { name, used }).collect();
    packages.sort_by(|a, b| b.used.cmp(&a.used).then(a.name.cmp(&b.name)));
    let cycles = count_cycles(&files);
    let loc = files.iter().map(|f| f.loc).sum();

    DesignGraph {
        project: project.into(),
        built_at: now_ms(),
        duration_ms: started.elapsed().as_millis() as i64,
        root: root.into(),
        stats: DesignStats { file_count: files.len(), loc, edge_count: edges.len(), orphans, cycles, truncated },
        files,
        edges,
        packages,
    }
}

/* ── Rollup ────────────────────────────────────────────────────────────── */

#[derive(Debug, Clone)]
pub struct Folder {
    pub path: String,
    pub files: usize,
    pub loc: usize,
    pub kind: FileKind,
}

#[derive(Debug, Clone)]
pub struct FolderEdge {
    pub from: String,
    pub to: String,
    pub count: usize,
}

/// Roll files up to directories at `depth` — the level at which a large
/// project's design is actually legible.
pub fn roll_up(g: &DesignGraph, depth: usize) -> (Vec<Folder>, Vec<FolderEdge>) {
    let key_for = |rel: &str| {
        let d = dirname_rel(rel);
        if d.is_empty() {
            "(root)".to_string()
        } else {
            d.split('/').take(depth.max(1)).collect::<Vec<_>>().join("/")
        }
    };
    let mut order: Vec<String> = Vec::new();
    let mut buckets: HashMap<String, (usize, usize, HashMap<FileKind, usize>)> = HashMap::new();
    for f in &g.files {
        let k = key_for(&f.path);
        let b = buckets.entry(k.clone()).or_insert_with(|| {
            order.push(k.clone());
            (0, 0, HashMap::new())
        });
        b.0 += 1;
        b.1 += f.loc;
        *b.2.entry(f.kind).or_default() += 1;
    }
    let mut counts: HashMap<(String, String), usize> = HashMap::new();
    for e in &g.edges {
        let (a, b) = (key_for(&e.from), key_for(&e.to));
        if a != b {
            *counts.entry((a, b)).or_default() += 1;
        }
    }
    let mut folders: Vec<Folder> = order
        .into_iter()
        .map(|p| {
            let (files, loc, kinds) = &buckets[&p];
            let kind = kinds.iter().max_by_key(|(k, c)| (**c, std::cmp::Reverse(k.label()))).map(|(k, _)| *k).unwrap_or(FileKind::Other);
            Folder { path: p, files: *files, loc: *loc, kind }
        })
        .collect();
    folders.sort_by(|a, b| b.loc.cmp(&a.loc));
    let mut edges: Vec<FolderEdge> = counts.into_iter().map(|((from, to), count)| FolderEdge { from, to, count }).collect();
    edges.sort_by(|a, b| a.from.cmp(&b.from).then(a.to.cmp(&b.to)));
    (folders, edges)
}

/* ── Search ────────────────────────────────────────────────────────────── */

const STOPWORDS: &[&str] = &[
    "a", "an", "the", "and", "or", "of", "to", "in", "on", "for", "with", "at", "by", "from", "into", "its", "it", "is",
    "are", "be", "this", "that", "these", "i", "ill", "im", "we", "lets", "let", "you", "your", "my", "start",
    "starting", "begin", "look", "looking", "check", "checking", "see", "first", "then", "next", "now", "current",
    "currently", "existing", "implementation", "implement", "code", "codebase", "file", "files", "some", "how",
    "what", "where", "which", "does", "do", "make", "sure", "up",
];

fn sub_words(v: &str) -> Vec<String> {
    static CAMEL: OnceLock<Regex> = OnceLock::new();
    let camel = CAMEL.get_or_init(|| Regex::new(r"([a-z0-9])([A-Z])").unwrap());
    camel
        .replace_all(v, "$1 $2")
        .split(|c: char| !c.is_ascii_alphanumeric())
        .map(|s| s.to_lowercase())
        .filter(|s| s.len() > 1)
        .collect()
}

pub fn tokenize(q: &str) -> Vec<String> {
    let lowered = q.to_lowercase().replace(['\'', '’'], "");
    let mut out: Vec<String> = Vec::new();
    for t in lowered.split(|c: char| !c.is_ascii_alphanumeric()).filter(|s| !s.is_empty()) {
        if !STOPWORDS.contains(&t) && !out.iter().any(|o| o == t) {
            out.push(t.to_string());
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub path: String,
    pub kind: FileKind,
    pub loc: usize,
    pub fan_in: usize,
    pub doc: Option<String>,
    pub symbols: Vec<String>,
    pub score: f64,
    pub matched: Vec<&'static str>,
    pub imports: Vec<String>,
    pub imported_by: Vec<String>,
}

/// Answer "where is the gallery page" from paths, symbols and doc comments
/// without reading a file. Path beats prose; tests are down-weighted.
pub fn search(g: &DesignGraph, query: &str, limit: usize) -> (Vec<String>, Vec<SearchHit>) {
    let tokens = tokenize(query);
    if tokens.is_empty() {
        return (tokens, vec![]);
    }
    let mut imported_by: HashMap<&str, Vec<String>> = HashMap::new();
    for e in &g.edges {
        imported_by.entry(e.to.as_str()).or_default().push(e.from.clone());
    }
    let phrase = tokens.join(" ");
    let mut scored: Vec<(f64, &DesignFile, Vec<&'static str>)> = Vec::new();
    for f in &g.files {
        let base = sub_words(&basename(&f.path));
        let dir = sub_words(&f.dir);
        let syms: HashSet<String> = f.symbols.iter().flat_map(|s| sub_words(s)).collect();
        let docw: Option<HashSet<String>> = f.doc.as_ref().map(|d| sub_words(d).into_iter().collect());
        let mut score = 0.0;
        let mut matched: Vec<&'static str> = Vec::new();
        let mark = |m: &'static str, matched: &mut Vec<&'static str>| {
            if !matched.contains(&m) {
                matched.push(m);
            }
        };
        for t in &tokens {
            if base.contains(t) {
                score += 6.0;
                mark("name", &mut matched);
            }
            if dir.contains(t) {
                score += 4.0;
                mark("path", &mut matched);
            }
            if syms.contains(t) {
                score += 4.0;
                mark("symbol", &mut matched);
            }
            if docw.as_ref().map(|d| d.contains(t)).unwrap_or(false) {
                score += 2.0;
                mark("doc", &mut matched);
            }
        }
        if score == 0.0 {
            continue;
        }
        let path_words = [dir.clone(), base.clone()].concat().join(" ");
        if tokens.len() > 1 && path_words.contains(&phrase) {
            score += 8.0;
            mark("phrase", &mut matched);
        }
        score += (((1 + f.fan_in) as f64).log2() * 1.5).min(4.0);
        if f.kind == FileKind::Test {
            score *= 0.5;
        }
        scored.push((score, f, matched));
    }
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap().then(a.1.path.cmp(&b.1.path)));
    let hits = scored
        .into_iter()
        .take(limit)
        .map(|(score, f, matched)| SearchHit {
            path: f.path.clone(),
            kind: f.kind,
            loc: f.loc,
            fan_in: f.fan_in,
            doc: f.doc.clone(),
            symbols: f.symbols.iter().take(12).cloned().collect(),
            score: (score * 100.0).round() / 100.0,
            matched,
            imports: f.imports.iter().take(12).cloned().collect(),
            imported_by: imported_by.get(f.path.as_str()).map(|v| v.iter().take(12).cloned().collect()).unwrap_or_default(),
        })
        .collect();
    (tokens, hits)
}

/* ── Store ─────────────────────────────────────────────────────────────── */

fn store_dir() -> PathBuf {
    crate::config::data_dir().join("design")
}

fn file_for(project: &str) -> PathBuf {
    let safe: String = project.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' }).collect();
    store_dir().join(format!("{safe}.json"))
}

pub fn save(g: &DesignGraph) -> Result<(), String> {
    std::fs::create_dir_all(store_dir()).map_err(|e| e.to_string())?;
    let json = serde_json::to_string(g).map_err(|e| e.to_string())?;
    std::fs::write(file_for(&g.project), json).map_err(|e| e.to_string())
}

pub fn load(project: &str) -> Option<DesignGraph> {
    serde_json::from_str(&std::fs::read_to_string(file_for(project)).ok()?).ok()
}

#[derive(Debug, Clone)]
pub struct GraphMeta {
    pub project: String,
    pub built_at: i64,
    pub file_count: usize,
    pub loc: usize,
}

pub fn list() -> Vec<GraphMeta> {
    let Ok(rd) = std::fs::read_dir(store_dir()) else { return vec![] };
    let mut out: Vec<GraphMeta> = rd
        .flatten()
        .filter(|e| e.path().extension().map(|x| x == "json").unwrap_or(false))
        .filter_map(|e| serde_json::from_str::<DesignGraph>(&std::fs::read_to_string(e.path()).ok()?).ok())
        .map(|g| GraphMeta { project: g.project, built_at: g.built_at, file_count: g.stats.file_count, loc: g.stats.loc })
        .collect();
    out.sort_by(|a, b| a.project.cmp(&b.project));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jsonc() {
        let s = strip_json_comments(r#"{ "paths": { "@/*": ["./*"] } // hi
        /* block */ }"#);
        assert!(s.contains("@/*"));
        assert!(!s.contains("block"));
    }

    #[test]
    fn tokens() {
        assert_eq!(tokenize("Where is the gallery page?"), vec!["gallery", "page"]);
        assert_eq!(sub_words("GalleryPage"), vec!["gallery", "page"]);
    }

    #[test]
    fn builds_self() {
        let root = env!("CARGO_MANIFEST_DIR");
        let g = build("devdeck-rs", root);
        assert!(g.stats.file_count > 10);
        assert!(g.edges.iter().any(|e| e.from == "src/main.rs"));
        let (_, hits) = search(&g, "porcelain status parser", 5);
        assert_eq!(hits.first().map(|h| h.path.as_str()), Some("src/git.rs"));
    }
}
