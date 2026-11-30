//! Per-provider JSONL parsers. Each adapter is a small state machine fed one
//! stdout line at a time; it writes only through `Sink`, which mutates the
//! stored session. Adapters never touch processes, storage or the UI.

use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use super::tools::{activity_for, effect_of, host_of, path_of, preview, summarise};
use super::types::*;
use crate::util::{first_line, now_ms};

pub const ROOT: &str = "root";
const MAX_MESSAGES: usize = 600;

pub fn synthetic_id(prefix: &str) -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    format!("{prefix}_{n:x}")
}

/// The write surface adapters are given.
pub struct Sink<'a> {
    pub s: &'a mut AgentSession,
}

impl Sink<'_> {
    pub fn cwd(&self) -> String {
        self.s.cwd.clone()
    }

    pub fn meta(&mut self, provider_session_id: Option<String>, model: Option<String>) {
        if provider_session_id.is_some() {
            self.s.provider_session_id = provider_session_id;
        }
        if model.is_some() {
            self.s.model = model;
        }
    }

    /// Insert a node, or replace the existing one with the same id.
    pub fn node(&mut self, node: AgentNode) {
        match self.s.nodes.iter_mut().find(|n| n.id == node.id) {
            Some(n) => *n = node,
            None => self.s.nodes.push(node),
        }
    }

    pub fn node_patch(&mut self, id: &str, f: impl FnOnce(&mut AgentNode)) {
        if let Some(n) = self.s.nodes.iter_mut().find(|n| n.id == id) {
            f(n);
        }
    }

    pub fn set_activity(&mut self, id: &str, activity: Option<String>) {
        self.node_patch(id, |n| n.activity = activity);
    }

    pub fn tool_start(&mut self, call: ToolCall) {
        if let Some(n) = self.s.nodes.iter_mut().find(|n| n.id == call.node_id) {
            n.tool_calls += 1;
            if let Some(p) = &call.path {
                if call.effect != ToolEffect::Execute && !n.files.contains(p) {
                    n.files.push(p.clone());
                }
            }
        }
        self.s.tool_calls.push(call);
    }

    pub fn tool_end(&mut self, id: &str, status: ToolStatus, result: Option<String>) {
        if let Some(c) = self.s.tool_calls.iter_mut().rev().find(|c| c.id == id) {
            c.status = status;
            c.result = result;
            c.ended_at = Some(now_ms());
        }
    }

    pub fn message(&mut self, node_id: &str, kind: MessageKind, text: String) {
        self.s.messages.push(AgentMessage {
            id: synthetic_id("msg"),
            node_id: node_id.to_string(),
            kind,
            text,
            at: now_ms(),
        });
        if self.s.messages.len() > MAX_MESSAGES {
            let drop = self.s.messages.len() - MAX_MESSAGES;
            self.s.messages.drain(0..drop);
        }
    }

    pub fn usage(&mut self, u: Usage) {
        self.s.usage = u;
    }

    /// Record the provider's verdict. The exit handler settles the run, so a
    /// provider that reports failure but exits 0 is still reported correctly.
    pub fn finish(&mut self, status: AgentStatus, result: Option<Option<String>>, error: Option<Option<String>>) {
        if let Some(r) = result {
            self.s.result = r;
        }
        if let Some(e) = error {
            self.s.error = e;
        }
        self.s.status = status;
    }
}

pub fn root_node(name: &str) -> AgentNode {
    AgentNode {
        id: ROOT.into(),
        parent_id: None,
        name: name.into(),
        kind: NodeKind::Root,
        status: NodeStatus::Running,
        task: None,
        started_at: now_ms(),
        ended_at: None,
        activity: None,
        tool_calls: 0,
        files: vec![],
        model: None,
    }
}

fn num(v: Option<&Value>) -> i64 {
    v.and_then(|x| x.as_f64()).map(|f| f as i64).unwrap_or(0)
}

fn st<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(|x| x.as_str())
}

pub trait Adapter: Send {
    fn init(&mut self, sink: &mut Sink);
    fn line(&mut self, raw: &str, sink: &mut Sink);
    fn close(&mut self, exit_code: Option<i32>, sink: &mut Sink);
}

pub fn create(provider: Provider) -> Box<dyn Adapter> {
    match provider {
        Provider::Claude => Box::new(Claude::new("Claude")),
        Provider::Codex => Box::new(Codex::default()),
        Provider::Gemini => Box::new(Agy::default()),
    }
}

pub(super) fn new_call(id: &str, node_id: &str, name: &str, input: &Value, cwd: &str) -> ToolCall {
    let effect = effect_of(name);
    ToolCall {
        id: id.into(),
        node_id: node_id.into(),
        name: name.into(),
        effect,
        summary: summarise(name, input, cwd),
        started_at: now_ms(),
        ended_at: None,
        status: ToolStatus::Running,
        result: None,
        path: matches!(effect, ToolEffect::Read | ToolEffect::Write).then(|| path_of(input, cwd)).flatten(),
        host: (effect == ToolEffect::Network).then(|| host_of(input)).flatten(),
    }
}

/* ── Claude Code stream-json ──────────────────────────────────────────── */

/// `claude -p --output-format stream-json --verbose --forward-subagent-text`.
///
/// `parent_tool_use_id` is what makes subagent attribution work: everything a
/// subagent says or does carries the id of the Task call that spawned it,
/// which is used directly as that subagent's node id.
pub struct Claude {
    root_label: &'static str,
    open: HashMap<String, (String, String)>,
    delegations: BTreeSet<String>,
    settled: bool,
    /// Usage per API message id. One message arrives as several events (one
    /// per content block), each repeating its usage, so it is replaced, not
    /// added; the running total is the sum over messages.
    live_usage: HashMap<String, (String, Usage)>,
}

impl Claude {
    pub fn new(root_label: &'static str) -> Self {
        Self { root_label, open: HashMap::new(), delegations: BTreeSet::new(), settled: false, live_usage: HashMap::new() }
    }

    /// Running token count while the run is in flight. The final `result`
    /// event replaces it with the CLI's own totals and cost.
    fn track_usage(&mut self, ev: &Value, sink: &mut Sink) {
        if self.settled {
            return;
        }
        let Some(msg) = ev.get("message") else { return };
        let Some(u) = msg.get("usage") else { return };
        let key = st(msg, "id").map(String::from).unwrap_or_else(|| synthetic_id("usage"));
        let model = st(msg, "model").filter(|m| !m.starts_with('<')).unwrap_or("unknown").to_string();
        self.live_usage.insert(
            key,
            (
                model,
                Usage {
                    input_tokens: num(u.get("input_tokens")),
                    output_tokens: num(u.get("output_tokens")),
                    cache_read_tokens: num(u.get("cache_read_input_tokens")),
                    cache_creation_tokens: num(u.get("cache_creation_input_tokens")),
                    ..Default::default()
                },
            ),
        );
        let mut total = Usage::default();
        for (model, x) in self.live_usage.values() {
            total.input_tokens += x.input_tokens;
            total.output_tokens += x.output_tokens;
            total.cache_read_tokens += x.cache_read_tokens;
            total.cache_creation_tokens += x.cache_creation_tokens;
            match total.by_model.iter_mut().find(|m| &m.model == model) {
                Some(m) => {
                    m.input_tokens += x.input_tokens;
                    m.output_tokens += x.output_tokens;
                    m.cache_read_tokens += x.cache_read_tokens;
                    m.cache_creation_tokens += x.cache_creation_tokens;
                }
                None => total.by_model.push(ModelUsage {
                    model: model.clone(),
                    input_tokens: x.input_tokens,
                    output_tokens: x.output_tokens,
                    cache_read_tokens: x.cache_read_tokens,
                    cache_creation_tokens: x.cache_creation_tokens,
                    cost_usd: None,
                }),
            }
        }
        total.by_model.sort_by(|a, b| (b.input_tokens + b.output_tokens).cmp(&(a.input_tokens + a.output_tokens)));
        sink.usage(total);
    }

    fn assistant(&mut self, ev: &Value, sink: &mut Sink) {
        self.track_usage(ev, sink);
        let node_id = st(ev, "parent_tool_use_id").unwrap_or(ROOT).to_string();
        if let Some(m) = ev.get("message").and_then(|m| st(m, "model")).filter(|m| !m.starts_with('<')) {
            let m = m.to_string();
            sink.node_patch(&node_id, |n| {
                if n.model.as_deref() != Some(m.as_str()) {
                    n.model = Some(m);
                }
            });
        }
        let Some(content) = ev.get("message").and_then(|m| m.get("content")).and_then(|c| c.as_array()) else {
            return;
        };
        let cwd = sink.cwd();
        for block in content {
            match st(block, "type") {
                Some(k @ ("text" | "thinking")) => {
                    let text = st(block, if k == "text" { "text" } else { "thinking" }).unwrap_or("");
                    if text.trim().is_empty() {
                        continue;
                    }
                    let kind = if k == "text" { MessageKind::Text } else { MessageKind::Thinking };
                    sink.message(&node_id, kind, text.to_string());
                }
                Some("tool_use") => {
                    let id = st(block, "id").map(String::from).unwrap_or_else(|| synthetic_id("tool"));
                    let name = st(block, "name").unwrap_or("tool").to_string();
                    let input = block.get("input").cloned().unwrap_or(Value::Null);
                    let call = new_call(&id, &node_id, &name, &input, &cwd);
                    let effect = call.effect;
                    let activity = activity_for(&call.name, &call.summary);
                    self.open.insert(id.clone(), (name.clone(), node_id.clone()));
                    sink.tool_start(call);
                    sink.set_activity(&node_id, Some(activity));

                    if effect == ToolEffect::Delegate {
                        let task = st(&input, "description")
                            .map(String::from)
                            .or_else(|| {
                                let f = first_line(st(&input, "prompt").unwrap_or(""), 200);
                                (!f.is_empty()).then_some(f)
                            });
                        self.delegations.insert(id.clone());
                        sink.node(AgentNode {
                            id: id.clone(),
                            parent_id: Some(node_id.clone()),
                            name: st(&input, "subagent_type").unwrap_or("subagent").into(),
                            kind: NodeKind::Subagent,
                            status: NodeStatus::Running,
                            task,
                            started_at: now_ms(),
                            ended_at: None,
                            activity: None,
                            tool_calls: 0,
                            files: vec![],
                            model: None,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    fn user(&mut self, ev: &Value, sink: &mut Sink) {
        let Some(content) = ev.get("message").and_then(|m| m.get("content")).and_then(|c| c.as_array()) else {
            return;
        };
        for block in content {
            if st(block, "type") != Some("tool_result") {
                continue;
            }
            let Some(id) = st(block, "tool_use_id") else { continue };
            let meta = self.open.remove(id);
            let is_error = block.get("is_error") == Some(&Value::Bool(true));
            let text = match block.get("content") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Array(a)) => a.iter().filter_map(|b| st(b, "text")).collect::<Vec<_>>().join(" "),
                _ => String::new(),
            };
            sink.tool_end(id, if is_error { ToolStatus::Error } else { ToolStatus::Ok }, Some(preview(&text)));
            if self.delegations.remove(id) {
                sink.node_patch(id, |n| {
                    n.status = if is_error { NodeStatus::Failed } else { NodeStatus::Done };
                    n.ended_at = Some(now_ms());
                    n.activity = None;
                });
            } else if let Some((_, node)) = meta {
                sink.set_activity(&node, None);
            }
        }
    }

    fn result(&mut self, ev: &Value, sink: &mut Sink) {
        self.settled = true;
        let u = ev.get("usage").cloned().unwrap_or(Value::Null);
        sink.usage(Usage {
            input_tokens: num(u.get("input_tokens")),
            output_tokens: num(u.get("output_tokens")),
            cache_read_tokens: num(u.get("cache_read_input_tokens")),
            cache_creation_tokens: num(u.get("cache_creation_input_tokens")),
            cost_usd: ev.get("total_cost_usd").and_then(|v| v.as_f64()),
            by_model: model_usage(ev.get("modelUsage")).unwrap_or_else(|| std::mem::take(&mut self.live_usage).into_values().fold(Vec::new(), |mut acc: Vec<ModelUsage>, (model, x)| {
                match acc.iter_mut().find(|m| m.model == model) {
                    Some(m) => {
                        m.input_tokens += x.input_tokens;
                        m.output_tokens += x.output_tokens;
                        m.cache_read_tokens += x.cache_read_tokens;
                        m.cache_creation_tokens += x.cache_creation_tokens;
                    }
                    None => acc.push(ModelUsage {
                        model,
                        input_tokens: x.input_tokens,
                        output_tokens: x.output_tokens,
                        cache_read_tokens: x.cache_read_tokens,
                        cache_creation_tokens: x.cache_creation_tokens,
                        cost_usd: None,
                    }),
                }
                acc
            })),
        });
        let failed = ev.get("is_error") == Some(&Value::Bool(true)) || st(ev, "subtype") != Some("success");
        let text = st(ev, "result").map(String::from);
        let err = failed.then(|| {
            text.clone().unwrap_or_else(|| format!("Run ended: {}", st(ev, "subtype").unwrap_or("error")))
        });
        sink.finish(
            if failed { AgentStatus::Failed } else { AgentStatus::Succeeded },
            Some(text),
            Some(err),
        );
    }
}

impl Adapter for Claude {
    fn init(&mut self, sink: &mut Sink) {
        sink.node(root_node(self.root_label));
    }

    fn line(&mut self, raw: &str, sink: &mut Sink) {
        let Ok(ev) = serde_json::from_str::<Value>(raw) else { return };
        match st(&ev, "type") {
            Some("system") if st(&ev, "subtype") == Some("init") => {
                sink.meta(st(&ev, "session_id").map(String::from), st(&ev, "model").map(String::from));
            }
            Some("assistant") => self.assistant(&ev, sink),
            Some("user") => self.user(&ev, sink),
            Some("result") => self.result(&ev, sink),
            _ => {}
        }
    }

    fn close(&mut self, exit_code: Option<i32>, sink: &mut Sink) {
        // The process is gone; nothing still open will report back.
        for id in std::mem::take(&mut self.delegations) {
            sink.node_patch(&id, |n| {
                n.status = NodeStatus::Failed;
                n.ended_at = Some(now_ms());
                n.activity = None;
            });
        }
        for (id, _) in std::mem::take(&mut self.open) {
            sink.tool_end(&id, ToolStatus::Error, Some("Run ended".into()));
        }
        if !self.settled {
            let ok = exit_code == Some(0);
            sink.finish(
                if ok { AgentStatus::Succeeded } else { AgentStatus::Failed },
                None,
                Some((!ok).then(|| format!("{} exited with code {}", self.root_label.to_lowercase(), code_str(exit_code)))),
            );
        }
    }
}

/// Claude Code's `modelUsage` on the result event: per-model tokens and cost.
fn model_usage(v: Option<&Value>) -> Option<Vec<ModelUsage>> {
    let obj = v?.as_object()?;
    let mut out: Vec<ModelUsage> = obj
        .iter()
        .map(|(model, u)| ModelUsage {
            model: model.clone(),
            input_tokens: num(u.get("inputTokens")),
            output_tokens: num(u.get("outputTokens")),
            cache_read_tokens: num(u.get("cacheReadInputTokens")),
            cache_creation_tokens: num(u.get("cacheCreationInputTokens")),
            cost_usd: u.get("costUSD").and_then(|c| c.as_f64()),
        })
        .collect();
    out.sort_by(|a, b| b.cost_usd.unwrap_or(0.0).partial_cmp(&a.cost_usd.unwrap_or(0.0)).unwrap_or(std::cmp::Ordering::Equal));
    (!out.is_empty()).then_some(out)
}

fn code_str(c: Option<i32>) -> String {
    c.map(|c| c.to_string()).unwrap_or_else(|| "null".into())
}

/* ── Codex exec --json ────────────────────────────────────────────────── */

/// Codex has no subagent concept, so its runs are a single root node. Item
/// payloads are read through fallback chains; an unrecognised item still
/// lands as a generic tool call rather than vanishing.
#[derive(Default)]
pub struct Codex {
    open: HashSet<String>,
    settled: bool,
}

impl Codex {
    fn item_type(item: &Value) -> String {
        st(item, "item_type").or_else(|| st(item, "type")).or_else(|| st(item, "kind")).unwrap_or("item").to_string()
    }

    fn text_of(item: &Value) -> String {
        for k in ["text", "message", "content", "summary"] {
            if let Some(s) = st(item, k) {
                if !s.trim().is_empty() {
                    return s.to_string();
                }
            }
        }
        String::new()
    }

    fn to_call(item: &Value, id: &str, cwd: &str) -> Option<ToolCall> {
        let ty = Self::item_type(item);
        if ty == "agent_message" || ty == "reasoning" {
            return None;
        }
        let first_change = item
            .get("changes")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
            .and_then(|c| st(c, "path"))
            .or_else(|| st(item, "path"))
            .map(String::from);
        let (name, summary) = match ty.as_str() {
            "command_execution" => (
                "Bash".to_string(),
                first_line(st(item, "command").or_else(|| st(item, "cmd")).unwrap_or("shell command"), 120),
            ),
            "file_change" => {
                let count = item.get("changes").and_then(|c| c.as_array()).map(|a| a.len()).unwrap_or(1);
                let s = match &first_change {
                    Some(f) if count > 1 => format!("{f} +{} more", count - 1),
                    Some(f) => f.clone(),
                    None => "file change".into(),
                };
                ("Edit".to_string(), s)
            }
            "web_search" => ("WebSearch".to_string(), st(item, "query").unwrap_or("web search").to_string()),
            "mcp_tool_call" => {
                let name = format!("{}:{}", st(item, "server").unwrap_or("mcp"), st(item, "tool").unwrap_or("call"));
                let input = item.get("arguments").or_else(|| item.get("input")).cloned().unwrap_or(Value::Null);
                let s = summarise(&name, &input, cwd);
                (name, s)
            }
            "todo_list" => {
                let n = item.get("items").or_else(|| item.get("todos")).and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
                ("TodoWrite".to_string(), format!("{n} todos"))
            }
            _ => {
                let s = summarise(&ty, item, cwd);
                (ty.clone(), s)
            }
        };
        let effect = effect_of(&name);
        Some(ToolCall {
            id: id.into(),
            node_id: ROOT.into(),
            name,
            effect,
            summary,
            started_at: now_ms(),
            ended_at: None,
            status: ToolStatus::Running,
            result: None,
            path: if ty == "file_change" { first_change } else { None },
            host: None,
        })
    }

    fn status_of(item: &Value) -> ToolStatus {
        let s = st(item, "status").unwrap_or("").to_lowercase();
        if s == "failed" || s == "error" {
            return ToolStatus::Error;
        }
        if let Some(code) = item.get("exit_code").and_then(|v| v.as_i64()) {
            if code != 0 {
                return ToolStatus::Error;
            }
        }
        ToolStatus::Ok
    }

    fn on_item(&mut self, ev: &Value, phase: &str, sink: &mut Sink) {
        let item = ev.get("item").unwrap_or(ev);
        let key = st(item, "id").or_else(|| st(ev, "item_id")).map(String::from).unwrap_or_else(|| synthetic_id("item"));
        let ty = Self::item_type(item);
        let cwd = sink.cwd();

        if ty == "agent_message" || ty == "reasoning" {
            if phase != "completed" {
                return;
            }
            let text = Self::text_of(item);
            if !text.trim().is_empty() {
                sink.message(ROOT, if ty == "reasoning" { MessageKind::Thinking } else { MessageKind::Text }, text);
            }
            return;
        }

        match phase {
            "started" => {
                if self.open.contains(&key) {
                    return;
                }
                let Some(call) = Self::to_call(item, &key, &cwd) else { return };
                let activity = activity_for(&call.name, &call.summary);
                self.open.insert(key);
                sink.tool_start(call);
                sink.set_activity(ROOT, Some(activity));
            }
            "completed" => {
                if !self.open.contains(&key) {
                    let Some(call) = Self::to_call(item, &key, &cwd) else { return };
                    sink.tool_start(call);
                }
                let output = st(item, "aggregated_output")
                    .or_else(|| st(item, "output"))
                    .or_else(|| st(item, "result"))
                    .unwrap_or("");
                sink.tool_end(&key, Self::status_of(item), (!output.is_empty()).then(|| preview(output)));
                self.open.remove(&key);
                sink.set_activity(ROOT, None);
            }
            _ => {}
        }
    }
}

impl Adapter for Codex {
    fn init(&mut self, sink: &mut Sink) {
        sink.node(root_node("Codex"));
    }

    fn line(&mut self, raw: &str, sink: &mut Sink) {
        let Ok(ev) = serde_json::from_str::<Value>(raw) else { return };
        // Some builds nest the payload under `msg`.
        let inner = ev.get("msg").cloned().unwrap_or_else(|| ev.clone());
        let ty = st(&inner, "type").or_else(|| st(&ev, "type")).unwrap_or("").to_string();
        match ty.as_str() {
            "thread.started" => sink.meta(
                st(&inner, "thread_id").or_else(|| st(&ev, "thread_id")).map(String::from),
                st(&inner, "model").or_else(|| st(&ev, "model")).map(String::from),
            ),
            "item.started" => self.on_item(&inner, "started", sink),
            "item.updated" => self.on_item(&inner, "updated", sink),
            "item.completed" => self.on_item(&inner, "completed", sink),
            "turn.completed" => {
                self.settled = true;
                let u = inner.get("usage").cloned().unwrap_or(Value::Null);
                sink.usage(Usage {
                    input_tokens: num(u.get("input_tokens")),
                    output_tokens: num(u.get("output_tokens")),
                    cache_read_tokens: num(u.get("cached_input_tokens").or_else(|| u.get("cache_read_input_tokens"))),
                    ..Default::default()
                });
                sink.finish(AgentStatus::Succeeded, None, None);
            }
            "turn.failed" => {
                self.settled = true;
                let msg = inner.get("error").and_then(|e| st(e, "message")).unwrap_or("Codex turn failed");
                sink.finish(AgentStatus::Failed, None, Some(Some(msg.to_string())));
            }
            "error" => {
                // Retries arrive as `error` without ending the turn.
                let msg = st(&inner, "message").unwrap_or("Codex error").to_string();
                sink.message(ROOT, MessageKind::Text, msg);
            }
            _ => {}
        }
    }

    fn close(&mut self, exit_code: Option<i32>, sink: &mut Sink) {
        for key in std::mem::take(&mut self.open) {
            sink.tool_end(&key, ToolStatus::Error, Some("Run ended".into()));
        }
        if !self.settled {
            let ok = exit_code == Some(0);
            sink.finish(
                if ok { AgentStatus::Succeeded } else { AgentStatus::Failed },
                None,
                Some((!ok).then(|| format!("codex exited with code {}", code_str(exit_code)))),
            );
        }
    }
}

/* ── Antigravity CLI (agy) --output-format stream-json ────────────────── */

/// Gemini runs go through the Antigravity CLI, which replaced Gemini CLI for
/// Google AI subscriptions. Its stream has three events, keyed by `event`:
/// `init`, `step_update` (one per step transition or text chunk) and
/// `result`. A step's index is its identity; `state` is ACTIVE until DONE.
#[derive(Default)]
pub struct Agy {
    /// Tool steps started and not yet DONE, by step index.
    open: HashSet<i64>,
    /// Assistant text so far, per step index.
    text: HashMap<i64, String>,
    settled: bool,
}

impl Agy {
    fn usage(u: Option<&Value>) -> Option<Usage> {
        let u = u?;
        Some(Usage {
            input_tokens: num(u.get("input_tokens")),
            output_tokens: num(u.get("output_tokens")) + num(u.get("thinking_tokens")),
            cache_read_tokens: num(u.get("cache_read_tokens")),
            ..Default::default()
        })
    }

    fn step(&mut self, p: &Value, sink: &mut Sink) {
        let idx = num(p.get("step_index"));
        let done = st(p, "state").map(|s| s.eq_ignore_ascii_case("DONE")).unwrap_or(false);
        match st(p, "step_type").unwrap_or("") {
            "agent_response" => {
                if let Some(d) = st(p, "text_delta") {
                    self.text.entry(idx).or_default().push_str(d);
                }
                if done {
                    if let Some(t) = self.text.remove(&idx).filter(|t| !t.trim().is_empty()) {
                        sink.message(ROOT, MessageKind::Text, t);
                    }
                }
            }
            "tool" => {
                let id = format!("step_{idx}");
                let info = p.get("tool_info").cloned().unwrap_or(Value::Null);
                if !self.open.contains(&idx) {
                    let name = st(p, "tool_name").or_else(|| st(&info, "name")).unwrap_or("tool").to_string();
                    let input = info.get("parameters").cloned().unwrap_or(Value::Null);
                    let call = new_call(&id, ROOT, &name, &input, &sink.cwd());
                    sink.set_activity(ROOT, Some(activity_for(&call.name, &call.summary)));
                    sink.tool_start(call);
                    self.open.insert(idx);
                }
                if done {
                    let (status, out) = match info.get("error").filter(|e| !e.is_null()) {
                        Some(e) => (ToolStatus::Error, st(e, "message").map(String::from).unwrap_or_else(|| e.to_string())),
                        None => (
                            ToolStatus::Ok,
                            match info.get("output") {
                                Some(Value::String(s)) => s.clone(),
                                Some(Value::Null) | None => String::new(),
                                Some(o) => o.to_string(),
                            },
                        ),
                    };
                    sink.tool_end(&id, status, (!out.is_empty()).then(|| preview(&out)));
                    self.open.remove(&idx);
                    sink.set_activity(ROOT, None);
                }
            }
            _ => {}
        }
    }
}

impl Adapter for Agy {
    fn init(&mut self, sink: &mut Sink) {
        sink.node(root_node("Gemini"));
    }

    fn line(&mut self, raw: &str, sink: &mut Sink) {
        let Ok(ev) = serde_json::from_str::<Value>(raw) else { return };
        let kind = st(&ev, "event").unwrap_or("");
        let p = ev.get(kind).unwrap_or(&Value::Null);
        match kind {
            "init" => {
                let model = st(p, "model").map(String::from);
                sink.node_patch(ROOT, |n| n.model = model.clone());
                sink.meta(st(p, "conversation_id").map(String::from), model);
            }
            "step_update" => {
                if sink.s.provider_session_id.is_none() {
                    sink.meta(st(p, "conversation_id").map(String::from), None);
                }
                self.step(p, sink);
            }
            "result" => {
                // The conversation id often arrives only here.
                if sink.s.provider_session_id.is_none() {
                    sink.meta(st(p, "conversation_id").map(String::from), None);
                }
                if let Some(u) = Self::usage(p.get("usage")) {
                    sink.usage(u);
                }
                let response = st(p, "response").map(String::from).filter(|r| !r.trim().is_empty());
                // Headless, agy soft-denies what it cannot ask about and then
                // stops with an empty reply. Say what it was not allowed.
                let denied: Vec<String> = p
                    .get("denied_actions")
                    .and_then(|d| d.as_array())
                    .map(|a| a.iter().filter_map(|x| st(x, "action").map(String::from)).collect())
                    .unwrap_or_default();
                let blocked = response.is_none() && !denied.is_empty();
                let ok = !blocked && st(p, "status").map(|s| s.eq_ignore_ascii_case("SUCCESS")).unwrap_or(false);
                let error = if blocked {
                    Some(format!(
                        "Stopped: it needed permission for {} that this run's access does not allow.",
                        denied.join(", ")
                    ))
                } else {
                    st(p, "error").map(String::from).or_else(|| (!ok).then(|| format!("agy reported {}", st(p, "status").unwrap_or("no status"))))
                };
                sink.finish(if ok { AgentStatus::Succeeded } else { AgentStatus::Failed }, Some(response), Some(if ok { None } else { error }));
                let status = if ok { NodeStatus::Done } else { NodeStatus::Failed };
                sink.node_patch(ROOT, |n| {
                    n.status = status;
                    n.ended_at = Some(now_ms());
                    n.activity = None;
                });
                self.settled = true;
            }
            _ => {}
        }
    }

    fn close(&mut self, exit_code: Option<i32>, sink: &mut Sink) {
        for idx in std::mem::take(&mut self.open) {
            sink.tool_end(&format!("step_{idx}"), ToolStatus::Error, Some("Run ended".into()));
        }
        if !self.settled {
            let ok = exit_code == Some(0);
            sink.finish(
                if ok { AgentStatus::Succeeded } else { AgentStatus::Failed },
                None,
                Some((!ok).then(|| format!("agy exited with code {}", code_str(exit_code)))),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> AgentSession {
        AgentSession {
            id: "s".into(),
            provider: Provider::Claude,
            project: "p".into(),
            cwd: "/proj".into(),
            prompt: "x".into(),
            status: AgentStatus::Running,
            mode: Some(Mode::Plan),
            resumed_from: None,
            source: Source::DevDeck,
            provider_session_id: None,
            model: None,
            started_at: 0,
            ended_at: None,
            exit_code: None,
            result: None,
            error: None,
            usage: Usage::default(),
            nodes: vec![],
            tool_calls: vec![],
            messages: vec![],
            ext: RunExt::default(),
        }
    }

    #[test]
    fn agy_stream() {
        let mut s = session();
        let mut a = Agy::default();
        let lines = [
            r#"{"event":"init","init":{"conversation_id":"c1","cwd":"/proj","model":"gemini-4-neon-high","tools":["run_command"],"permission_mode":"request-review"}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":1,"state":"ACTIVE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"git status"}}}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":1,"state":"DONE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"git status"},"output":"clean"}}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":2,"state":"ACTIVE","step_type":"agent_response","text_delta":"All "}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":2,"state":"DONE","step_type":"agent_response","text_delta":"good."}}"#,
            r#"{"event":"result","result":{"conversation_id":"c1","status":"SUCCESS","response":"All good.","num_turns":1,"usage":{"input_tokens":10,"output_tokens":4,"thinking_tokens":2,"cache_read_tokens":1,"total_tokens":17}}}"#,
        ];
        let mut sink = Sink { s: &mut s };
        a.init(&mut sink);
        for l in lines {
            a.line(l, &mut sink);
        }
        a.close(Some(0), &mut sink);
        assert_eq!(s.provider_session_id.as_deref(), Some("c1"));
        assert_eq!(s.model.as_deref(), Some("gemini-4-neon-high"));
        assert_eq!(s.tool_calls.len(), 1);
        assert_eq!(s.tool_calls[0].status, ToolStatus::Ok);
        assert_eq!(s.messages.last().unwrap().text, "All good.");
        assert_eq!((s.status, s.result.as_deref()), (AgentStatus::Succeeded, Some("All good.")));
        assert_eq!(s.usage.output_tokens, 6);

        let mut f = session();
        let mut sink = Sink { s: &mut f };
        let mut a = Agy::default();
        a.init(&mut sink);
        a.line(r#"{"event":"result","result":{"status":"ERROR","error":"unknown model"}}"#, &mut sink);
        a.close(Some(1), &mut sink);
        assert_eq!((f.status, f.error.as_deref()), (AgentStatus::Failed, Some("unknown model")));

        // A soft-denied action: SUCCESS, an empty reply, and what was denied.
        let mut d = session();
        let mut sink = Sink { s: &mut d };
        let mut a = Agy::default();
        a.init(&mut sink);
        a.line(r#"{"event":"result","result":{"conversation_id":"c9","status":"SUCCESS","response":"","denied_actions":[{"action":"command","display_name":"Bash"}]}}"#, &mut sink);
        a.close(Some(0), &mut sink);
        assert_eq!(d.status, AgentStatus::Failed);
        assert_eq!(d.provider_session_id.as_deref(), Some("c9"));
        assert!(d.error.unwrap().contains("permission for command"));
    }

    #[test]
    fn live_usage_counts_each_message_once() {
        let mut s = session();
        let mut a = Claude::new("Claude");
        let mut sink = Sink { s: &mut s };
        a.init(&mut sink);
        for l in [
            r#"{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":10,"output_tokens":2,"cache_read_input_tokens":50},"content":[{"type":"thinking","thinking":"x"}]}}"#,
            r#"{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":10,"output_tokens":7,"cache_read_input_tokens":50},"content":[{"type":"text","text":"y"}]}}"#,
            r#"{"type":"assistant","message":{"id":"m2","usage":{"input_tokens":4,"output_tokens":3},"content":[{"type":"text","text":"z"}]}}"#,
        ] {
            a.line(l, &mut sink);
        }
        // m1 repeated with its final output count, then m2.
        assert_eq!(s.usage.input_tokens, 14);
        assert_eq!(s.usage.output_tokens, 10);
        assert_eq!(s.usage.cache_read_tokens, 50);
        assert_eq!(s.usage.cost_usd, None);
    }

    #[test]
    fn usage_and_models_per_node() {
        let mut s = session();
        let mut a = Claude::new("Claude");
        let mut sink = Sink { s: &mut s };
        a.init(&mut sink);
        for l in [
            r#"{"type":"assistant","message":{"id":"m1","model":"claude-sonnet-x","usage":{"input_tokens":10,"output_tokens":5},"content":[{"type":"tool_use","id":"t1","name":"Task","input":{"subagent_type":"advisor","description":"check approach"}}]}}"#,
            r#"{"type":"assistant","parent_tool_use_id":"t1","message":{"id":"m2","model":"claude-opus-x","usage":{"input_tokens":40,"output_tokens":20},"content":[{"type":"text","text":"Use a column."}]}}"#,
        ] {
            a.line(l, &mut sink);
        }
        assert_eq!(s.nodes.iter().find(|n| n.id == "root").unwrap().model.as_deref(), Some("claude-sonnet-x"));
        assert_eq!(s.nodes.iter().find(|n| n.id == "t1").unwrap().model.as_deref(), Some("claude-opus-x"));
        assert_eq!(s.usage.by_model.len(), 2);
        assert_eq!(s.usage.by_model[0].model, "claude-opus-x");
        let mut sink = Sink { s: &mut s };
        a.line(r#"{"type":"result","subtype":"success","total_cost_usd":0.5,"usage":{},"modelUsage":{"claude-sonnet-x":{"inputTokens":10,"outputTokens":5,"costUSD":0.1},"claude-opus-x":{"inputTokens":40,"outputTokens":20,"costUSD":0.4}},"result":"ok"}"#, &mut sink);
        assert_eq!(s.usage.by_model[0].cost_usd, Some(0.4));
        assert_eq!(s.usage.by_model[1].model, "claude-sonnet-x");
    }

    #[test]
    fn claude_subagents() {
        let mut s = session();
        let mut a = Claude::new("Claude");
        let mut sink = Sink { s: &mut s };
        a.init(&mut sink);
        for l in [
            r#"{"type":"system","subtype":"init","session_id":"abc","model":"opus"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Task","input":{"subagent_type":"Explore","description":"find scan"}}]}}"#,
            r#"{"type":"assistant","parent_tool_use_id":"t1","message":{"content":[{"type":"tool_use","id":"t2","name":"Read","input":{"file_path":"lib/scan.ts"}}]}}"#,
            r#"{"type":"user","parent_tool_use_id":"t1","message":{"content":[{"type":"tool_result","tool_use_id":"t2","content":"ok"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"done"}]}]}}"#,
            r#"{"type":"result","subtype":"success","total_cost_usd":0.12,"usage":{"input_tokens":10,"output_tokens":5},"result":"All good"}"#,
        ] {
            a.line(l, &mut sink);
        }
        a.close(Some(0), &mut sink);
        assert_eq!(s.provider_session_id.as_deref(), Some("abc"));
        assert_eq!(s.nodes.len(), 2);
        let sub = s.nodes.iter().find(|n| n.id == "t1").unwrap();
        assert_eq!(sub.status, NodeStatus::Done);
        assert_eq!(sub.files, vec!["/proj/lib/scan.ts"]);
        assert_eq!(s.status, AgentStatus::Succeeded);
        assert_eq!(s.usage.cost_usd, Some(0.12));
        assert_eq!(s.result.as_deref(), Some("All good"));
    }
}
