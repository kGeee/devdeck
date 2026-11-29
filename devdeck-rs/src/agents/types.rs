//! Normalised agent model. Claude, Codex and Gemini each stream a different
//! JSONL dialect; everything above `adapters` speaks only these types.
//!
//! Serialised camelCase so sessions archived by the Next.js DevDeck load as-is.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    #[default]
    Claude,
    Codex,
    Gemini,
}

pub const PROVIDERS: [Provider; 3] = [Provider::Claude, Provider::Codex, Provider::Gemini];

impl Provider {
    pub fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Gemini => "gemini",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Gemini => "Gemini",
        }
    }
    pub fn short(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Gemini => "Gemini",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Plan,
    Edit,
    Full,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Plan => "Plan only",
            Self::Edit => "Edit files",
            Self::Full => "Full access",
        }
    }
    pub fn hint(self) -> &'static str {
        match self {
            Self::Plan => "Reads and reasons. Cannot change files.",
            Self::Edit => "May write inside this project.",
            Self::Full => "No guardrails. Runs any command.",
        }
    }
}

impl Default for Mode {
    fn default() -> Self {
        Self::Plan
    }
}

/// Where a session came from. DevDeck launches and owns its own runs; a
/// terminal session is one Claude Code wrote by itself, read back from its
/// transcript, so DevDeck can show it but not cancel or steer it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    #[default]
    DevDeck,
    Terminal,
}

impl Source {
    pub fn is_devdeck(&self) -> bool {
        *self == Self::DevDeck
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentStatus {
    Starting,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    /// DevDeck stopped (crash, force quit) while the run was in flight. Set
    /// on the next launch from the run's snapshot and event log.
    Interrupted,
}

impl AgentStatus {
    pub fn live(self) -> bool {
        matches!(self, Self::Starting | Self::Running)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeStatus {
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeKind {
    Root,
    Subagent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentNode {
    pub id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub kind: NodeKind,
    pub status: NodeStatus,
    pub task: Option<String>,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    /// What this node is doing right now ("Reading scan.rs").
    pub activity: Option<String>,
    pub tool_calls: u32,
    pub files: Vec<String>,
    /// Model this node ran on, from its own messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolStatus {
    Running,
    Ok,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolEffect {
    Read,
    Write,
    Execute,
    Search,
    Network,
    Delegate,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    pub id: String,
    pub node_id: String,
    pub name: String,
    pub effect: ToolEffect,
    pub summary: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub status: ToolStatus,
    pub result: Option<String>,
    pub path: Option<String>,
    pub host: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageKind {
    Text,
    Thinking,
    /// A prompt typed by the person. Only terminal sessions have these: a
    /// DevDeck run has exactly one prompt, held on the session itself.
    User,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentMessage {
    pub id: String,
    pub node_id: String,
    pub kind: MessageKind,
    pub text: String,
    pub at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_creation_tokens: i64,
    pub cost_usd: Option<f64>,
    /// The same, split by model (main, advisor, subagents).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by_model: Vec<ModelUsage>,
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelUsage {
    pub model: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cache_creation_tokens: i64,
    /// Reported by the CLI at the end of the run; None while it is live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSession {
    pub id: String,
    pub provider: Provider,
    pub project: String,
    pub cwd: String,
    pub prompt: String,
    pub status: AgentStatus,
    /// None for runs archived before the mode was recorded. Those were not
    /// reliably Plan-only (most of them wrote files), so nothing may treat a
    /// missing mode as read-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    #[serde(default)]
    pub resumed_from: Option<String>,
    /// Omitted on disk for DevDeck's own runs, so the archive format the web
    /// app reads is unchanged.
    #[serde(default, skip_serializing_if = "Source::is_devdeck")]
    pub source: Source,
    pub provider_session_id: Option<String>,
    pub model: Option<String>,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub exit_code: Option<i32>,
    pub result: Option<String>,
    pub error: Option<String>,
    pub usage: Usage,
    pub nodes: Vec<AgentNode>,
    pub tool_calls: Vec<ToolCall>,
    pub messages: Vec<AgentMessage>,
    /// Orchestration fields. Flattened and omitted when empty, so archives
    /// written before they existed (and the web app's) still round-trip.
    #[serde(flatten)]
    pub ext: RunExt,
}

impl AgentSession {
    pub fn mode_label(&self) -> &'static str {
        self.mode.map(|m| m.label()).unwrap_or("mode unknown")
    }
}

/// Per-run settings and links added for orchestration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunExt {
    /// Spending cap handed to the CLI (Claude only enforces it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_usd: Option<f64>,
    /// Model asked for at launch; `model` is what the CLI reported using.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    /// Set when the run worked in its own git worktree instead of the
    /// project's checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<WorktreeRef>,
    /// Models, advisor and subagents the run was launched with (Claude).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_setup: Option<super::setup::AgentSetup>,
    /// The Noon task this session is, when Noon launched it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noon: Option<NoonRef>,
    /// The orchestrator run that handed this run its task (a Gemini worker
    /// started through `delegate_gemini`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run: Option<String>,
}

/// What Noon says about a task it launched. DevDeck shows it and never acts
/// on the task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoonRef {
    pub session: String,
    /// The agent's name in Noon ("Agent 2"), when it has one.
    pub name: Option<String>,
    pub title: String,
    /// `working`, `waiting for input`, `in review` or `ended`.
    pub state: String,
    /// `approval`, `input` or `reply`: what a live task waits on you for.
    pub needs: Option<String>,
    pub branch: String,
    pub live: bool,
    /// Files changed against the task's base, when Noon has counted them.
    pub files_changed: Option<usize>,
}

impl NoonRef {
    /// Blocked until the person acts: a permission prompt or a question.
    pub fn blocked(&self) -> bool {
        self.live && matches!(self.needs.as_deref(), Some("approval" | "input"))
    }

    /// The state as a row shows it.
    pub fn state_label(&self) -> &'static str {
        if !self.live {
            return "ended";
        }
        match self.needs.as_deref() {
            Some("approval") => "needs approval",
            Some("input") => "asked a question",
            Some("reply") => "waiting for you",
            _ if self.state == "in review" => "in review",
            _ => "working",
        }
    }
}

/// A DevDeck-owned linked worktree. Written next to the worktree as JSON and
/// copied onto every run that works in it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeRef {
    pub id: String,
    pub project: String,
    /// The project's own checkout, where merges land.
    pub project_path: String,
    pub path: String,
    pub branch: String,
    /// Branch the project was on when the worktree was made (None if detached).
    pub base_branch: Option<String>,
    /// Commit the worktree forked from; every diff is taken against it.
    pub base_sha: String,
    /// First line of the prompt that created it, for lists.
    pub label: String,
    pub created_at: i64,
}

#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub id: String,
    pub provider: Provider,
    pub project: String,
    pub prompt: String,
    pub status: AgentStatus,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub subagents: usize,
    pub tool_calls: usize,
    pub cost_usd: Option<f64>,
    pub activity: Option<String>,
    pub source: Source,
    pub worktree_path: Option<String>,
    pub worktree_branch: Option<String>,
    pub mode: Option<Mode>,
    pub resumed_from: Option<String>,
    pub budget_usd: Option<f64>,
    /// The provider gave a session id, so the conversation can be continued.
    pub resumable: bool,
    pub error: Option<String>,
    /// "sonnet · advisor opus · 3 subagents" for runs launched with a setup.
    pub setup: Option<String>,
    /// Set for a task Noon launched.
    pub noon: Option<NoonRef>,
    /// The orchestrator run this one works for.
    pub parent_run: Option<String>,
}

impl SessionSummary {
    pub fn of(s: &AgentSession) -> Self {
        Self {
            id: s.id.clone(),
            provider: s.provider,
            project: s.project.clone(),
            prompt: s.prompt.clone(),
            status: s.status,
            started_at: s.started_at,
            ended_at: s.ended_at,
            subagents: s.nodes.iter().filter(|n| n.kind == NodeKind::Subagent).count(),
            tool_calls: s.tool_calls.len(),
            cost_usd: s.usage.cost_usd,
            activity: s.nodes.iter().find(|n| n.kind == NodeKind::Root).and_then(|n| n.activity.clone()),
            source: s.source,
            worktree_path: s.ext.worktree.as_ref().map(|w| w.path.clone()),
            worktree_branch: s.ext.worktree.as_ref().map(|w| w.branch.clone()),
            mode: s.mode,
            resumed_from: s.resumed_from.clone(),
            budget_usd: s.ext.budget_usd,
            resumable: s.provider_session_id.is_some(),
            error: s.error.as_ref().map(|e| crate::util::truncate(e, 300)),
            setup: s.ext.agent_setup.as_ref().map(|x| x.summary()),
            noon: s.ext.noon.clone(),
            parent_run: s.ext.parent_run.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProviderInfo {
    pub id: Provider,
    pub installed: bool,
    pub version: Option<String>,
    /// False when installed but unable to complete a run (no credentials…).
    pub ready: bool,
    pub reason: Option<String>,
}
