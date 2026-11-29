//! Agent setup: which model does the work, which stronger model it may ask
//! for advice, and which subagents it may hand work to.
//!
//! Everything here is expressed through Claude Code's own CLI, so nothing is
//! simulated:
//!
//! - the main model is `--model`;
//! - DevDeck's subagents (the advisor among them) are `--agents` JSON, each
//!   with its own model and tool list;
//! - turning a subagent off is a `--disallowedTools Task(<name>)` rule;
//! - a default model for subagents that do not name one is the
//!   `CLAUDE_CODE_SUBAGENT_MODEL` environment variable;
//! - when to consult the advisor, and how often, is an instruction appended
//!   to the system prompt. That part is guidance the model follows, not a
//!   limit DevDeck enforces, and the UI says so.
//!
//! Codex and Gemini have no subagents; for them only the main model applies.
//!
//! Gemini can still work *for* a Claude run: with `gemini` set, the run gets
//! a `delegate_gemini` MCP tool (see `orch::bridge`) that starts Gemini CLI
//! runs, signed in with the user's Google account, as its workers.

use serde::{Deserialize, Serialize};
use std::path::Path;

use super::types::Provider;

/// Model aliases offered for Claude. The CLI resolves each to its current
/// model; anything else can still be typed in.
pub const CLAUDE_MODELS: [(&str, &str); 4] = [
    ("haiku", "Quick lookups, renames, small mechanical edits."),
    ("sonnet", "Everyday features and fixes across a few files."),
    ("opus", "Cross-cutting changes, tricky debugging, design calls."),
    ("fable", "The hardest problems, where getting it right matters most."),
];

/// Relative cost and depth, 1–4, for the model cards. Not prices.
pub fn model_scale(alias: &str) -> (u8, u8) {
    match alias {
        "haiku" => (1, 1),
        "sonnet" => (2, 3),
        "opus" => (3, 4),
        "fable" => (4, 4),
        _ => (0, 0),
    }
}

pub const ADVISOR_NAME: &str = "advisor";

/// The MCP tool a Claude run calls to hand a task to Gemini.
pub const GEMINI_TOOL: &str = "mcp__devdeck__delegate_gemini";

/// Gemini CLI runs a Claude orchestrator may start as workers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GeminiWorkers {
    /// Passed to `gemini -m`; None is the CLI's default model.
    #[serde(default)]
    pub model: Option<String>,
}

const ORCHESTRATOR_PROMPT: &str = "You are the orchestrator of this run. Gemini agents do the hands-on work; you plan, decide and verify. \
Hand implementation, search and test work to Gemini with the `delegate_gemini` tool: one self-contained task per call, naming the files, \
the goal and how to check it is done, because a worker sees nothing of this conversation. Calls that touch different files may run at the \
same time; never give two running workers the same files. Read what each worker changed (git diff) before building on it, and send a \
follow-up task when it fell short. Do the final check yourself before reporting the task done.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Trigger {
    BeforeFirstEdit,
    AfterTwoFailures,
    BeforeFinishing,
    WhenUnsure,
}

impl Trigger {
    pub const ALL: [Trigger; 4] = [Trigger::BeforeFirstEdit, Trigger::AfterTwoFailures, Trigger::BeforeFinishing, Trigger::WhenUnsure];

    pub fn label(self) -> &'static str {
        match self {
            Self::BeforeFirstEdit => "Before the first file edit, to check the approach",
            Self::AfterTwoFailures => "After two failed attempts at the same step",
            Self::BeforeFinishing => "Before declaring the task done",
            Self::WhenUnsure => "Whenever it is unsure between options",
        }
    }

    fn instruction(self) -> &'static str {
        match self {
            Self::BeforeFirstEdit => "before you make your first file change, describe your intended approach and ask for a check",
            Self::AfterTwoFailures => "when the same step has failed twice, ask what you are missing before trying again",
            Self::BeforeFinishing => "before you report the task as done, summarise what you changed and ask for a review",
            Self::WhenUnsure => "whenever you are choosing between approaches and unsure which is right",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Advisor {
    pub model: String,
    pub triggers: Vec<Trigger>,
    /// Asked of the main model, not enforced.
    pub max_consults: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// Ships with Claude Code (Explore, Plan, general-purpose).
    Builtin,
    /// Defined by the project in `.claude/agents/*.md`.
    Project,
    /// Defined by DevDeck and passed with `--agents`.
    DevDeck,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Self::Builtin => "built in",
            Self::Project => ".claude/agents",
            Self::DevDeck => "DevDeck",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Subagent {
    pub name: String,
    pub source: Source,
    pub enabled: bool,
    /// For DevDeck subagents, the model they run on (None: the subagent
    /// default). Built-in and project subagents keep their own definition.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub description: String,
    /// What the subagent may do, for display ("read", "read · run").
    #[serde(default)]
    pub can: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Preset {
    Fast,
    Balanced,
    Max,
    /// Fable plans and checks; Gemini workers do the work.
    Orchestrate,
    Custom,
}

impl Preset {
    pub const ALL: [Preset; 5] = [Preset::Fast, Preset::Balanced, Preset::Max, Preset::Orchestrate, Preset::Custom];
    pub fn label(self) -> &'static str {
        match self {
            Self::Fast => "Fast and cheap",
            Self::Balanced => "Balanced",
            Self::Max => "Max quality",
            Self::Orchestrate => "Fable + Gemini",
            Self::Custom => "Custom",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSetup {
    pub preset: Preset,
    /// Main model; None is the CLI's default.
    pub model: Option<String>,
    pub advisor: Option<Advisor>,
    /// Model for subagents that do not name their own.
    pub subagent_model: Option<String>,
    pub subagents: Vec<Subagent>,
    /// Gemini workers the main model can hand tasks to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gemini: Option<GeminiWorkers>,
}

impl Default for AgentSetup {
    fn default() -> Self {
        Self::preset(Preset::Balanced, &[])
    }
}

/* ── Built-in and DevDeck subagents ──────────────────────────────────── */

struct Def {
    name: &'static str,
    description: &'static str,
    can: &'static str,
    tools: &'static [&'static str],
    prompt: &'static str,
}

const BUILTINS: [(&str, &str); 3] = [
    ("Explore", "Searches the codebase and reports back"),
    ("Plan", "Researches before a plan-mode answer"),
    ("general-purpose", "Takes on any multi-step side task"),
];

const DEVDECK_AGENTS: [Def; 2] = [
    Def {
        name: "test-runner",
        description: "Runs the project's tests and summarises the failures. Use after changing code, and hand it the command if you know it.",
        can: "read · run",
        tools: &["Bash", "Read", "Grep", "Glob"],
        prompt: "You run tests and report. Find and run the project's test command (or the one you are given). \
                 Report which tests failed, the key lines of each failure, and the most likely cause. Do not edit files.",
    },
    Def {
        name: "reviewer",
        description: "Reviews the current changes for bugs, missed cases and unclear code. Use before reporting a task as done.",
        can: "read",
        tools: &["Bash", "Read", "Grep", "Glob"],
        prompt: "You review code changes. Run `git diff` (and `git status` for new files) to see what changed. \
                 List concrete problems in order of severity: bugs, missed edge cases, broken callers, unclear code. \
                 Cite file and line. Do not edit files; if everything looks right, say so in one line.",
    },
];

const ADVISOR_PROMPT: &str = "You are an advisor to another agent that is doing a coding task. It will ask you a question, \
usually about its approach or about why something is failing. Read whatever files you need to answer well. \
Give a direct recommendation with the reasoning that matters, and point out risks it has not mentioned. \
Be brief. You never edit files or run commands that change anything.";

/// Subagents a project declares in `.claude/agents/*.md`: (name, description, model).
pub fn project_agents(project_path: &str) -> Vec<(String, String, Option<String>)> {
    let dir = Path::new(project_path).join(".claude/agents");
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    let mut out = Vec::new();
    for e in entries.flatten() {
        let p = e.path();
        if p.extension().map(|x| x != "md").unwrap_or(true) {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&p) else { continue };
        let (mut name, mut desc, mut model) = (None, String::new(), None);
        if let Some(rest) = raw.strip_prefix("---") {
            for line in rest.lines().skip(1).take_while(|l| l.trim() != "---") {
                if let Some((k, v)) = line.split_once(':') {
                    let v = v.trim().trim_matches('"').to_string();
                    match k.trim() {
                        "name" => name = Some(v),
                        "description" => desc = v,
                        "model" if v != "inherit" && !v.is_empty() => model = Some(v),
                        _ => {}
                    }
                }
            }
        }
        let name = name.unwrap_or_else(|| p.file_stem().unwrap_or_default().to_string_lossy().to_string());
        out.push((name, desc, model));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

impl AgentSetup {
    /// A preset applied over the subagents a project has.
    pub fn preset(p: Preset, project: &[(String, String, Option<String>)]) -> Self {
        let mut s = Self { preset: p, model: None, advisor: None, subagent_model: None, subagents: vec![], gemini: None };
        for (name, desc) in BUILTINS {
            s.subagents.push(Subagent { name: name.into(), source: Source::Builtin, enabled: true, model: None, description: desc.into(), can: "read".into() });
        }
        for d in &DEVDECK_AGENTS {
            s.subagents.push(Subagent {
                name: d.name.into(),
                source: Source::DevDeck,
                enabled: false,
                model: None,
                description: d.description.split(". ").next().unwrap_or(d.description).trim_end_matches('.').into(),
                can: d.can.into(),
            });
        }
        for (name, desc, model) in project {
            s.subagents.push(Subagent { name: name.clone(), source: Source::Project, enabled: true, model: model.clone(), description: desc.clone(), can: String::new() });
        }
        let set = |s: &mut Self, name: &str, on: bool, model: Option<&str>| {
            if let Some(a) = s.subagents.iter_mut().find(|a| a.name == name) {
                a.enabled = on;
                if model.is_some() {
                    a.model = model.map(String::from);
                }
            }
        };
        match p {
            Preset::Fast => {
                s.model = Some("haiku".into());
                s.subagent_model = Some("haiku".into());
                set(&mut s, "Plan", false, None);
                set(&mut s, "general-purpose", false, None);
            }
            Preset::Balanced | Preset::Custom => {
                s.model = Some("sonnet".into());
                s.advisor = Some(Advisor { model: "opus".into(), triggers: vec![Trigger::BeforeFirstEdit, Trigger::AfterTwoFailures, Trigger::WhenUnsure], max_consults: 4 });
                set(&mut s, "test-runner", true, Some("haiku"));
                set(&mut s, "reviewer", true, Some("opus"));
            }
            Preset::Max => {
                s.model = Some("opus".into());
                s.advisor = Some(Advisor { model: "fable".into(), triggers: Trigger::ALL.to_vec(), max_consults: 6 });
                set(&mut s, "test-runner", true, Some("sonnet"));
                set(&mut s, "reviewer", true, Some("opus"));
            }
            Preset::Orchestrate => {
                // Claude's own helpers are off so the work goes to Gemini;
                // Explore stays for quick reads the orchestrator wants itself.
                s.model = Some("fable".into());
                s.gemini = Some(GeminiWorkers::default());
                set(&mut s, "Plan", false, None);
                set(&mut s, "general-purpose", false, None);
            }
        }
        s
    }

    /// Bring a saved setup up to date with the project's current subagents:
    /// new ones appear (on), deleted ones disappear.
    pub fn reconcile(&mut self, project: &[(String, String, Option<String>)]) {
        self.subagents.retain(|a| a.source != Source::Project || project.iter().any(|(n, _, _)| *n == a.name));
        for (name, desc, model) in project {
            match self.subagents.iter_mut().find(|a| a.source == Source::Project && a.name == *name) {
                Some(a) => {
                    a.description = desc.clone();
                    a.model = model.clone();
                }
                None => self.subagents.push(Subagent { name: name.clone(), source: Source::Project, enabled: true, model: model.clone(), description: desc.clone(), can: String::new() }),
            }
        }
        let fresh = Self::preset(Preset::Custom, &[]);
        for a in fresh.subagents {
            if !self.subagents.iter().any(|x| x.name == a.name) {
                self.subagents.push(a);
            }
        }
    }

    pub fn enabled(&self) -> impl Iterator<Item = &Subagent> {
        self.subagents.iter().filter(|a| a.enabled)
    }

    /// "sonnet · advisor opus · 3 subagents", for the composer and run list.
    pub fn summary(&self) -> String {
        let mut parts = vec![self.model.clone().unwrap_or_else(|| "default model".into())];
        if let Some(a) = &self.advisor {
            parts.push(format!("advisor {}", a.model));
        }
        if let Some(g) = &self.gemini {
            parts.push(format!("gemini workers{}", g.model.as_deref().map(|m| format!(" ({m})")).unwrap_or_default()));
        }
        let n = self.enabled().count();
        parts.push(format!("{n} subagent{}", if n == 1 { "" } else { "s" }));
        parts.join(" · ")
    }

    /// CLI arguments and environment for Claude Code, plus the instructions
    /// to append to the system prompt.
    pub fn claude_launch(&self) -> Launch {
        let mut agents = serde_json::Map::new();
        for a in self.enabled().filter(|a| a.source == Source::DevDeck) {
            let Some(d) = DEVDECK_AGENTS.iter().find(|d| d.name == a.name) else { continue };
            let mut def = serde_json::json!({ "description": d.description, "prompt": d.prompt, "tools": d.tools });
            if let Some(m) = a.model.as_deref().filter(|m| !m.is_empty()) {
                def["model"] = m.into();
            }
            agents.insert(d.name.into(), def);
        }
        let mut instructions = None;
        if let Some(adv) = &self.advisor {
            agents.insert(
                ADVISOR_NAME.into(),
                serde_json::json!({
                    "description": "A stronger model to ask for a second opinion on your approach or on a failure you cannot explain. Ask it a specific question.",
                    "prompt": ADVISOR_PROMPT,
                    "tools": ["Read", "Grep", "Glob"],
                    "model": adv.model,
                }),
            );
            let when: Vec<&str> = adv.triggers.iter().map(|t| t.instruction()).collect();
            let when = if when.is_empty() { "only when you are truly stuck".to_string() } else { when.join("; ") };
            instructions = Some(format!(
                "An `{ADVISOR_NAME}` subagent running a stronger model ({}) is available for advice. Consult it {when}. \
                 Ask it one specific question each time and include the context it needs. Consult it at most {} times in this run.",
                adv.model, adv.max_consults
            ));
        }
        let mut disallowed = Vec::new();
        for a in self.subagents.iter().filter(|a| !a.enabled && a.source != Source::DevDeck) {
            // The delegation tool is `Task` in older Claude Code and `Agent`
            // in newer releases; a rule for the other is ignored.
            disallowed.push(format!("Task({})", a.name));
            disallowed.push(format!("Agent({})", a.name));
        }
        if self.gemini.is_some() {
            instructions = Some(match instructions {
                Some(i) => format!("{ORCHESTRATOR_PROMPT}\n\n{i}"),
                None => ORCHESTRATOR_PROMPT.to_string(),
            });
        }
        let mut env = Vec::new();
        if let Some(m) = self.subagent_model.as_deref().filter(|m| !m.is_empty()) {
            env.push(("CLAUDE_CODE_SUBAGENT_MODEL".to_string(), m.to_string()));
        }
        Launch {
            agents_json: (!agents.is_empty()).then(|| serde_json::Value::Object(agents).to_string()),
            disallowed,
            env,
            instructions,
            gemini: self.gemini.clone(),
        }
    }
}

/// What a setup adds to a launch.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Launch {
    pub agents_json: Option<String>,
    pub disallowed: Vec<String>,
    pub env: Vec<(String, String)>,
    pub instructions: Option<String>,
    /// Set when the run gets the `delegate_gemini` tool.
    pub gemini: Option<GeminiWorkers>,
}

/* ── Per-project defaults ─────────────────────────────────────────────── */

fn store_path(project: &str) -> std::path::PathBuf {
    let safe: String = project.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' }).collect();
    crate::config::data_dir().join("agent-setup").join(format!("{safe}.json"))
}

/// The project's saved setup, or Balanced, reconciled with the subagents
/// the project declares today.
pub fn load(project: &str, project_path: &str) -> AgentSetup {
    let declared = project_agents(project_path);
    let saved = std::fs::read_to_string(store_path(project)).ok().and_then(|raw| serde_json::from_str::<AgentSetup>(&raw).ok());
    match saved {
        Some(mut s) => {
            s.reconcile(&declared);
            s
        }
        None => AgentSetup::preset(Preset::Balanced, &declared),
    }
}

pub fn save(project: &str, s: &AgentSetup) -> Result<(), String> {
    let p = store_path(project);
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&p, serde_json::to_string_pretty(s).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

/// Whether a provider takes subagents and an advisor at all.
pub fn supports_agents(p: Provider) -> bool {
    p == Provider::Claude
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn balanced_launch() {
        let s = AgentSetup::preset(Preset::Balanced, &[("db-migrator".into(), "Writes migrations".into(), Some("sonnet".into()))]);
        assert_eq!(s.model.as_deref(), Some("sonnet"));
        let l = s.claude_launch();
        let agents: serde_json::Value = serde_json::from_str(l.agents_json.as_deref().unwrap()).unwrap();
        assert_eq!(agents["advisor"]["model"], "opus");
        assert_eq!(agents["reviewer"]["model"], "opus");
        assert_eq!(agents["test-runner"]["model"], "haiku");
        assert!(agents.get("Explore").is_none(), "built-ins are not redefined");
        assert!(l.instructions.unwrap().contains("at most 4 times"));
        assert!(l.disallowed.is_empty());
        assert_eq!(s.summary(), "sonnet · advisor opus · 6 subagents");
    }

    #[test]
    fn turning_things_off() {
        let mut s = AgentSetup::preset(Preset::Fast, &[]);
        assert!(s.advisor.is_none());
        let l = s.claude_launch();
        assert!(l.agents_json.is_none());
        assert!(l.disallowed.contains(&"Task(Plan)".to_string()));
        assert_eq!(l.env, vec![("CLAUDE_CODE_SUBAGENT_MODEL".to_string(), "haiku".to_string())]);
        s.subagents.retain(|a| a.name != "Explore");
        s.reconcile(&[]);
        assert!(s.subagents.iter().any(|a| a.name == "Explore"), "built-ins come back");
    }

    #[test]
    fn fable_orchestrates_gemini() {
        let s = AgentSetup::preset(Preset::Orchestrate, &[]);
        assert_eq!(s.model.as_deref(), Some("fable"));
        let l = s.claude_launch();
        assert!(l.gemini.is_some());
        assert!(l.instructions.unwrap().contains("delegate_gemini"));
        assert!(l.disallowed.contains(&"Agent(general-purpose)".to_string()));
        assert!(s.summary().contains("gemini workers"));
        // Older saved setups have no `gemini` key.
        let old: AgentSetup = serde_json::from_str(r#"{"preset":"balanced","model":"sonnet","advisor":null,"subagentModel":null,"subagents":[]}"#).unwrap();
        assert!(old.gemini.is_none());
    }

    #[test]
    fn reads_project_agents() {
        let dir = std::env::temp_dir().join(format!("devdeck-agents-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join(".claude/agents")).unwrap();
        std::fs::write(dir.join(".claude/agents/sql.md"), "---\nname: sql-writer\ndescription: Writes SQL\nmodel: sonnet\n---\nYou write SQL.").unwrap();
        std::fs::write(dir.join(".claude/agents/plain.md"), "No front matter.").unwrap();
        let a = project_agents(&dir.to_string_lossy());
        assert_eq!(a, vec![("plain".into(), String::new(), None), ("sql-writer".into(), "Writes SQL".into(), Some("sonnet".into()))]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
