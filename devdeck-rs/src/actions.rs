//! Project-declared actions: parameterised commands a project exposes through
//! `devdeck.json` (or a "devdeck" key in package.json).
//!
//! Trust boundary: the command comes from a file inside the user's own
//! project — the same trust level as the package.json scripts. What is NOT
//! trusted is the input typed into the form. Values are validated against the
//! declared type and passed as separate argv elements with no shell, so a
//! value can never become a second command.

use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;

use crate::util::{has_control_chars, normalize};

const MAX_ACTIONS: usize = 24;
const MAX_INPUTS: usize = 8;
const MAX_ARGS: usize = 32;
const MAX_VALUE: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputType {
    String,
    Select,
    Boolean,
    /// A select populated from the project's own git branches.
    Branch,
}

#[derive(Debug, Clone)]
pub struct ActionInput {
    pub name: String,
    pub label: String,
    pub kind: InputType,
    pub required: bool,
    pub placeholder: Option<String>,
    pub pattern: Option<String>,
    pub options: Vec<String>,
    pub default_value: Option<String>,
    pub flag: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ProjectAction {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
    pub command: String,
    pub args: Vec<String>,
    pub inputs: Vec<ActionInput>,
    pub confirm: Option<String>,
    pub danger: bool,
    pub cwd: Option<String>,
}

fn s(v: Option<&Value>) -> Option<String> {
    v.and_then(|v| v.as_str()).map(|s| s.trim()).filter(|s| !s.is_empty()).map(String::from)
}

fn ident_ok(name: &str) -> bool {
    Regex::new(r"^[a-zA-Z][a-zA-Z0-9_]*$").unwrap().is_match(name)
}

fn parse_input(raw: &Value) -> Option<ActionInput> {
    let o = raw.as_object()?;
    let name = s(o.get("name"))?;
    if !ident_ok(&name) {
        return None;
    }
    let kind = match s(o.get("type")).as_deref().unwrap_or("string") {
        "string" => InputType::String,
        "select" => InputType::Select,
        "boolean" => InputType::Boolean,
        "branch" => InputType::Branch,
        _ => return None,
    };
    let options: Vec<String> = o
        .get("options")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).take(50).collect())
        .unwrap_or_default();
    if kind == InputType::Select && options.is_empty() {
        return None;
    }
    // A malformed regex would otherwise fail every run of the action.
    let pattern = s(o.get("pattern")).filter(|p| Regex::new(p).is_ok());
    Some(ActionInput {
        label: s(o.get("label")).unwrap_or_else(|| name.clone()),
        name,
        kind,
        required: o.get("required") != Some(&Value::Bool(false)),
        placeholder: s(o.get("placeholder")),
        pattern,
        options,
        default_value: s(o.get("default")).or_else(|| s(o.get("defaultValue"))),
        flag: s(o.get("flag")),
    })
}

fn parse_action(raw: &Value) -> Option<ProjectAction> {
    let o = raw.as_object()?;
    let id = s(o.get("id"))?;
    if !Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9_-]*$").unwrap().is_match(&id) {
        return None;
    }
    let command = s(o.get("command"))?;
    if has_control_chars(&command) {
        return None;
    }
    let args = o
        .get("args")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str())
                .filter(|v| !has_control_chars(v))
                .take(MAX_ARGS)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let mut inputs: Vec<ActionInput> = Vec::new();
    if let Some(arr) = o.get("inputs").and_then(|v| v.as_array()) {
        for entry in arr.iter().take(MAX_INPUTS) {
            if let Some(p) = parse_input(entry) {
                if !inputs.iter().any(|i| i.name == p.name) {
                    inputs.push(p);
                }
            }
        }
    }
    Some(ProjectAction {
        label: s(o.get("label")).unwrap_or_else(|| id.clone()),
        id,
        description: s(o.get("description")),
        command,
        args,
        inputs,
        confirm: s(o.get("confirm")),
        danger: o.get("danger") == Some(&Value::Bool(true)),
        cwd: s(o.get("cwd")),
    })
}

fn read_json(p: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()
}

/// Load and validate a project's declared actions. Never fails.
pub fn load_actions(project_path: &str) -> Vec<ProjectAction> {
    let root = Path::new(project_path);
    let source = read_json(&root.join("devdeck.json"))
        .and_then(|m| m.get("actions").and_then(|a| a.as_array()).cloned())
        .or_else(|| {
            read_json(&root.join("package.json")).and_then(|p| {
                p.get("devdeck").and_then(|d| d.get("actions")).and_then(|a| a.as_array()).cloned()
            })
        });
    let Some(source) = source else { return vec![] };
    let mut out: Vec<ProjectAction> = Vec::new();
    for raw in source.iter().take(MAX_ACTIONS) {
        if let Some(a) = parse_action(raw) {
            if !out.iter().any(|x| x.id == a.id) {
                out.push(a);
            }
        }
    }
    out
}

/* ── Worktree preparation ──────────────────────────────────────────────── */

/// A command run with no shell: the program, then each argument as its own
/// argv element.
#[derive(Debug, Clone, PartialEq)]
pub struct SetupCommand {
    pub command: String,
    pub args: Vec<String>,
}

/// How to make a fresh worktree of this project usable. A new worktree has
/// none of the ignored files (`.env.local`, `node_modules`), so most builds
/// fail in it until these run.
#[derive(Debug, Clone, PartialEq)]
pub struct WorktreeConfig {
    /// Paths relative to the project root, copied into the worktree.
    pub copy: Vec<String>,
    pub setup: Option<SetupCommand>,
    pub setup_timeout_secs: u64,
}

impl Default for WorktreeConfig {
    fn default() -> Self {
        Self { copy: vec![], setup: None, setup_timeout_secs: 600 }
    }
}

/// A relative path that stays inside the root: no absolute paths, no `..`.
fn safe_rel(p: &str) -> Option<String> {
    let p = p.trim();
    if p.is_empty() || has_control_chars(p) {
        return None;
    }
    let ok = Path::new(p).components().all(|c| matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir));
    ok.then(|| p.to_string())
}

/// The `worktree` key, in either of these shapes:
///
/// ```json
/// { "copy": [".env.local"], "setup": ["npm", "ci"] }
/// { "setup": { "command": "npm", "args": ["ci"] }, "setupTimeout": 900 }
/// ```
pub fn parse_worktree_config(v: &Value) -> WorktreeConfig {
    let mut c = WorktreeConfig::default();
    if let Some(a) = v.get("copy").and_then(|x| x.as_array()) {
        c.copy = a.iter().filter_map(|x| x.as_str()).filter_map(safe_rel).take(MAX_ARGS).collect();
    }
    let argv: Vec<String> = match v.get("setup") {
        Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str()).map(String::from).collect(),
        Some(Value::Object(o)) => match s(o.get("command")) {
            Some(cmd) => {
                let mut out = vec![cmd];
                if let Some(a) = o.get("args").and_then(|x| x.as_array()) {
                    out.extend(a.iter().filter_map(|x| x.as_str()).map(String::from));
                }
                out
            }
            None => vec![],
        },
        // A bare string is one program name; there is no shell to split it.
        Some(Value::String(cmd)) if !cmd.trim().contains(char::is_whitespace) => vec![cmd.trim().to_string()],
        _ => vec![],
    };
    if let Some((cmd, args)) = argv.split_first() {
        let cmd = cmd.trim();
        let cmd_ok = !cmd.is_empty() && !has_control_chars(cmd) && (!cmd.contains('/') || safe_rel(cmd).is_some());
        if cmd_ok && args.len() <= MAX_ARGS && !args.iter().any(|a| has_control_chars(a)) {
            c.setup = Some(SetupCommand { command: cmd.to_string(), args: args.to_vec() });
        }
    }
    if let Some(t) = v.get("setupTimeout").and_then(|x| x.as_u64()) {
        c.setup_timeout_secs = t.clamp(10, 3600);
    }
    c
}

/// The project's worktree preparation, from devdeck.json or package.json's
/// "devdeck" key. Never fails; a project without one gets the default.
pub fn load_worktree_config(project_path: &str) -> WorktreeConfig {
    let root = Path::new(project_path);
    read_json(&root.join("devdeck.json"))
        .and_then(|m| m.get("worktree").cloned())
        .or_else(|| read_json(&root.join("package.json")).and_then(|p| p.get("devdeck").and_then(|d| d.get("worktree")).cloned()))
        .map(|v| parse_worktree_config(&v))
        .unwrap_or_default()
}

#[derive(Debug, Clone)]
pub struct ResolvedCommand {
    pub file: String,
    pub args: Vec<String>,
    pub cwd: String,
}

fn inside(root: &Path, p: &Path) -> bool {
    p == root || p.starts_with(root)
}

/// Validate values against the declared inputs and build the argv.
pub fn resolve_action(
    action: &ProjectAction,
    project_path: &str,
    values: &HashMap<String, String>,
) -> Result<ResolvedCommand, String> {
    let mut resolved: HashMap<&str, String> = HashMap::new();

    for input in &action.inputs {
        let raw = values.get(&input.name).map(|s| s.trim().to_string()).unwrap_or_default();
        if input.kind == InputType::Boolean {
            resolved.insert(&input.name, if raw == "true" { "true".into() } else { "false".into() });
            continue;
        }
        let mut value = raw;
        if value.is_empty() {
            if let Some(d) = &input.default_value {
                value = d.clone();
            }
        }
        if value.is_empty() {
            if input.required {
                return Err(format!("\"{}\" is required", input.label));
            }
            resolved.insert(&input.name, String::new());
            continue;
        }
        if value.chars().count() > MAX_VALUE {
            return Err(format!("\"{}\" is too long", input.label));
        }
        if has_control_chars(&value) {
            return Err(format!("\"{}\" contains invalid characters", input.label));
        }
        if input.kind == InputType::Select && !input.options.contains(&value) {
            return Err(format!("\"{value}\" is not a valid choice for {}", input.label));
        }
        if let Some(pat) = &input.pattern {
            // Anchored, so a pattern cannot match a substring of something longer.
            let re = Regex::new(&format!("^(?:{pat})$")).map_err(|e| e.to_string())?;
            if !re.is_match(&value) {
                return Err(format!("\"{}\" is not in the expected format", input.label));
            }
        }
        resolved.insert(&input.name, value);
    }

    let by_name: HashMap<&str, &ActionInput> = action.inputs.iter().map(|i| (i.name.as_str(), i)).collect();
    let solo = Regex::new(r"^\{([a-zA-Z][a-zA-Z0-9_]*)\}$").unwrap();
    let inner = Regex::new(r"\{([a-zA-Z][a-zA-Z0-9_]*)\}").unwrap();
    let mut args = Vec::new();

    for template in &action.args {
        if let Some(c) = solo.captures(template) {
            let key = c.get(1).unwrap().as_str();
            match by_name.get(key) {
                Some(input) if input.kind == InputType::Boolean => {
                    // A boolean contributes its flag or disappears — never "".
                    if resolved.get(key).map(|v| v == "true").unwrap_or(false) {
                        if let Some(flag) = &input.flag {
                            args.push(flag.clone());
                        }
                    }
                }
                Some(_) => {
                    let v = resolved.get(key).cloned().unwrap_or_default();
                    if !v.is_empty() {
                        args.push(v);
                    }
                }
                None => args.push(template.clone()),
            }
            continue;
        }
        // Interpolation inside a larger element still yields ONE argv element.
        let out = inner.replace_all(template, |c: &regex::Captures| {
            let key = &c[1];
            resolved.get(key).cloned().unwrap_or_else(|| c[0].to_string())
        });
        args.push(out.to_string());
    }

    let root = normalize(Path::new(project_path));
    let cwd = match &action.cwd {
        Some(c) => normalize(&root.join(c)),
        None => root.clone(),
    };
    if !inside(&root, &cwd) {
        return Err("Action cwd escapes the project directory".into());
    }

    let mut file = action.command.clone();
    if file.contains('/') {
        let abs = normalize(&root.join(&file));
        if !inside(&root, &abs) {
            return Err("Action command escapes the project directory".into());
        }
        file = abs.to_string_lossy().to_string();
    }

    Ok(ResolvedCommand { file, args, cwd: cwd.to_string_lossy().to_string() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn action() -> ProjectAction {
        parse_action(&serde_json::json!({
            "id": "release",
            "command": "./scripts/release.sh",
            "args": ["--branch", "{branch}", "v{version}", "{dry}"],
            "inputs": [
                {"name": "branch", "type": "string"},
                {"name": "version", "pattern": "\\d+\\.\\d+\\.\\d+"},
                {"name": "dry", "type": "boolean", "flag": "--dry-run", "required": false}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn worktree_config_shapes() {
        let a = parse_worktree_config(&serde_json::json!({"copy": [".env.local", "../secret", "/etc/passwd", "config/dev.json"], "setup": ["npm", "ci"]}));
        assert_eq!(a.copy, vec![".env.local", "config/dev.json"]);
        assert_eq!(a.setup, Some(SetupCommand { command: "npm".into(), args: vec!["ci".into()] }));
        let b = parse_worktree_config(&serde_json::json!({"setup": {"command": "./scripts/setup.sh", "args": ["--fast"]}, "setupTimeout": 5}));
        assert_eq!(b.setup.unwrap().command, "./scripts/setup.sh");
        assert_eq!(b.setup_timeout_secs, 10);
        // No shell: a string with spaces is refused, and so is an escaping path.
        assert_eq!(parse_worktree_config(&serde_json::json!({"setup": "npm ci && rm -rf /"})).setup, None);
        assert_eq!(parse_worktree_config(&serde_json::json!({"setup": ["../../bin/evil"]})).setup, None);
    }

    #[test]
    fn resolves_argv() {
        let mut v = HashMap::new();
        v.insert("branch".into(), "main".into());
        v.insert("version".into(), "1.2.3".into());
        v.insert("dry".into(), "true".into());
        let r = resolve_action(&action(), "/p", &v).unwrap();
        assert_eq!(r.file, "/p/scripts/release.sh");
        assert_eq!(r.args, vec!["--branch", "main", "v1.2.3", "--dry-run"]);
    }

    #[test]
    fn rejects_bad_pattern_and_escape() {
        let mut v = HashMap::new();
        v.insert("branch".into(), "main".into());
        v.insert("version".into(), "1.2.3; rm -rf /".into());
        assert!(resolve_action(&action(), "/p", &v).is_err());
        let mut a = action();
        a.command = "../evil".into();
        v.insert("version".into(), "1.2.3".into());
        assert!(resolve_action(&a, "/p", &v).is_err());
    }
}
